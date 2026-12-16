//! What the app reads from a video in the ISO base media file format (MP4, and
//! QuickTime's .mov, which it grew from): its brand, and its first video track's codec,
//! size and length; and the rewrite that makes an iPhone's .mov an MP4 without
//! re-encoding (1.5).
//!
//! Why: the mautrix bridges refuse a video sent as `video/quicktime` (the Signal bridge
//! takes only what Signal Desktop plays: MP4, Ogg and WebM), and a .mov from a phone is
//! an MP4 in all but its brand. Its tracks (H.264 or HEVC, AAC) are what an MP4 holds;
//! only the `ftyp` box names QuickTime. That box is rewritten in place, at the same
//! size, so no offset into the file moves (the sample tables point at absolute
//! positions).
//!
//! The reading is careful: every length is checked against what is there (a box that
//! claims more than the file holds ends the walk), it goes only as deep as the boxes it
//! looks for, and a file that does not add up is no movie (`None`). Nothing here panics
//! on what a file says.
//!
//! It also tells whether a video is HEVC, and HDR: the terminal converts such a video to
//! H.264 before it is sent ([`crate::transcode`]), because Signal Desktop does not play
//! HEVC everywhere. A file on disk is read by seeking ([`Movie::read_from`]): only its
//! `ftyp` and `moov` boxes, never the media data, which is nearly all of it.

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

// Files on disk are read only by the terminal (`transcode`); the browser hands bytes.
#[cfg(any(not(target_family = "wasm"), test))]
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

/// What a video file says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Movie {
    /// The `ftyp` box names QuickTime (`qt  `) as its major brand.
    pub quicktime: bool,
    /// The sample entry of the first video track: `avc1` (H.264), `hvc1` (HEVC), ...
    pub codec: Option<[u8; 4]>,
    /// The size the first video track is shown at, turned as its matrix says (a phone
    /// held upright records landscape frames and a quarter turn); 0 when not known.
    pub width: u32,
    pub height: u32,
    /// The movie's length, from its header.
    pub duration: Option<Duration>,
    /// The first video track's pictures are HDR: a `colr` box of its sample entry names
    /// the PQ or the HLG transfer function (an iPhone's "HDR video" is HLG).
    pub hdr: Option<Hdr>,
    /// The sample entry of the first audio track: `mp4a` (AAC), `lpcm`, ...; `None`
    /// when there is none (or its entry cannot be read).
    pub audio: Option<[u8; 4]>,
    /// The first audio track's sample entry can be read and is one an MP4 holds, or
    /// there is no audio track. Only the first counts: an iPhone 16 records its spatial
    /// sound (`apac`) as a second track beside the AAC one, which players that cannot
    /// play it pass over.
    pub mp4_sound: bool,
}

/// The transfer function of an HDR video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hdr {
    /// SMPTE ST 2084, "HDR10".
    Pq,
    /// ARIB STD-B67, hybrid log-gamma: an iPhone's.
    Hlg,
}

/// Video codecs an MP4 holds, so a QuickTime file with one of them is an MP4 in all but
/// its brand. Others (ProRes, raw, ...) stay QuickTime: no MP4 player would play them.
const MP4_CODECS: [&[u8; 4]; 6] = [b"avc1", b"avc3", b"hvc1", b"hev1", b"av01", b"mp4v"];
/// Audio codecs an MP4 holds, by their sample entries: AAC (and MP3, which an MP4 holds
/// as `mp4a` too), (E-)AC-3, Opus and FLAC. QuickTime's PCM (`lpcm`, `sowt`, `twos`,
/// `in24`, `fl32`, ...), as a camera or a Mac may write, is not among them, nor is its
/// own entry for MP3 (`.mp3`): a browser and the stricter players refuse them in an MP4.
const MP4_AUDIO: [&[u8; 4]; 5] = [b"mp4a", b"ac-3", b"ec-3", b"Opus", b"fLaC"];
/// The sample entries of HEVC: parameter sets in the entry (`hvc1`, what an iPhone
/// writes) or in the stream (`hev1`).
#[cfg(any(not(target_family = "wasm"), test))]
const HEVC_CODECS: [&[u8; 4]; 2] = [b"hvc1", b"hev1"];
/// The transfer functions of HDR video (ISO/IEC 23091-2, as QuickTime numbers them
/// too): PQ (SMPTE ST 2084) and HLG (ARIB STD-B67).
const PQ: u16 = 16;
const HLG: u16 = 18;
/// The fixed fields of a visual sample entry, before the boxes inside it (`hvcC`,
/// `colr`, ...): reserved bytes, the data reference, sizes, resolutions, the frame
/// count, the compressor's name, the depth and a last 16-bit field.
const VISUAL_ENTRY: usize = 78;
/// The most of a `moov` box [`Movie::read_from`] reads into memory: a phone's is well
/// under a megabyte for an hour of video; more is no file of a phone's.
#[cfg(any(not(target_family = "wasm"), test))]
const MAX_MOOV: u64 = 64 << 20;
/// The most of an `ftyp` box it reads: a few brands. (The browser's big files are read
/// in the same way, slice by slice: `matrix::big_upload`.)
pub(crate) const MAX_FTYP: u64 = 4096;
/// The most boxes it steps over at the top of a file looking for `moov`.
pub(crate) const MAX_BOXES: usize = 1024;

impl Movie {
    /// Reads `data` as a whole file. `None` when it is no ISO media file, or no `moov`
    /// box is found (a file cut short, or a fragmented stream's first part).
    pub fn read(data: &[u8]) -> Option<Self> {
        let ftyp = first_box(data, b"ftyp")?;
        let moov = child(data, b"moov")?;
        Self::from_boxes(ftyp, moov)
    }

    /// [`Movie::read`] for a file that is not in memory: only its `ftyp` and `moov`
    /// boxes are read, every other box (the media data) is stepped over by seeking.
    /// `None` as there, and also when the file cannot be read, when `moov` is larger
    /// than [`MAX_MOOV`] or is not among the first [`MAX_BOXES`] boxes. Reads a file:
    /// not for the interface thread.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn read_from(file: &mut (impl Read + Seek)) -> Option<Self> {
        let (ftyp, moov) = ftyp_and_moov(file)?;
        Self::from_boxes(&ftyp, &moov)
    }

    /// What the bodies of the `ftyp` and the `moov` box say: for a file read box by box
    /// (here from a disk, in the browser from slices of a big file).
    pub(crate) fn from_boxes(ftyp: &[u8], moov: &[u8]) -> Option<Self> {
        let quicktime = ftyp.get(..4)? == b"qt  ";
        let duration = child(moov, b"mvhd").and_then(movie_duration);
        let tracks = || {
            boxes(moov)
                .filter(|(kind, _)| kind == b"trak")
                .map(|(_, trak)| trak)
        };
        let video = tracks().find_map(video_track).unwrap_or_default();
        let sound = tracks().find_map(|trak| media(trak, b"soun"));
        let audio = sound.and_then(sample_codec);
        let mp4_sound = sound.is_none() || audio.is_some_and(|codec| among(&MP4_AUDIO, codec));
        Some(Self {
            quicktime,
            codec: video.codec,
            width: video.width,
            height: video.height,
            duration,
            hdr: video.hdr,
            audio,
            mp4_sound,
        })
    }

    /// The video is HEVC (H.265), as an iPhone set to "High Efficiency" records it.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn hevc(&self) -> bool {
        self.codec.is_some_and(|codec| among(&HEVC_CODECS, codec))
    }

    /// A QuickTime file whose video, and sound if it has any, an MP4 holds:
    /// [`quicktime_to_mp4`] makes an MP4 of it.
    pub fn mp4_in_all_but_brand(&self) -> bool {
        self.quicktime
            && self.codec.is_some_and(|codec| among(&MP4_CODECS, codec))
            && self.mp4_sound
    }
}

/// Whether `codec` is one of `known`.
fn among(known: &[&[u8; 4]], codec: [u8; 4]) -> bool {
    known.iter().any(|known| **known == codec)
}

/// Rewrites the `ftyp` box of a QuickTime file as an MP4's, in place and at the same
/// size: the major brand `qt  ` becomes `mp42`, and a compatible `qt  ` becomes `isom`.
/// False, and `data` untouched, when the file does not start with a QuickTime `ftyp`.
/// Only for a file [`Movie::mp4_in_all_but_brand`] says so of.
pub fn quicktime_to_mp4(data: &mut [u8]) -> bool {
    let Some((kind, header, size)) = box_at(data, 0) else {
        return false;
    };
    if kind != *b"ftyp" {
        return false;
    }
    // The brands: the major one, the minor version, then the compatible ones.
    let Some((major_and_minor, compatible)) = data
        .get_mut(header..size)
        .and_then(|body| body.split_first_chunk_mut::<8>())
        .filter(|(major_and_minor, _)| major_and_minor.starts_with(b"qt  "))
    else {
        return false;
    };
    *major_and_minor = *b"mp42\0\0\0\0";
    for brand in compatible.as_chunks_mut::<4>().0 {
        if brand == b"qt  " {
            *brand = *b"isom";
        }
    }
    true
}

/// The box starting at `at`: its type, the length of its header and its whole size,
/// all within `data`; `None` when it does not fit.
fn box_at(data: &[u8], at: usize) -> Option<([u8; 4], usize, usize)> {
    let rest = data.get(at..)?;
    let size32 = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?);
    let kind: [u8; 4] = rest.get(4..8)?.try_into().ok()?;
    let (header, size) = match size32 {
        // To the end of the file.
        0 => (8, rest.len() as u64),
        // A 64-bit size after the type.
        1 => (16, u64::from_be_bytes(rest.get(8..16)?.try_into().ok()?)),
        size => (8, u64::from(size)),
    };
    let size = usize::try_from(size).ok()?;
    (size >= header && size <= rest.len()).then_some((kind, header, size))
}

/// The boxes one after another in `data`, each as its type and its body; the walk ends
/// at the first one that does not fit.
fn boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let (kind, header, size) = box_at(data, at)?;
        let body = data.get(at + header..at + size)?;
        at += size;
        Some((kind, body))
    })
}

/// The body of the first box of type `kind` in `data`.
fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .find(|(found, _)| found == kind)
        .map(|(_, body)| body)
}

/// The body of the box at the very start of `data`, if it is of type `kind`.
fn first_box<'a>(data: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    boxes(data)
        .next()
        .filter(|(found, _)| found == kind)
        .map(|(_, body)| body)
}

/// The path of boxes `path` down from `data`.
fn descend<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    path.iter()
        .try_fold(data, |inside, kind| child(inside, kind))
}

/// The 32-bit number at `at` in `data`; `None` past its end (however far).
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// The 64-bit number at `at` in `data`; `None` past its end (however far).
fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at.checked_add(8)?)?;
    Some(u64::from_be_bytes(bytes.try_into().ok()?))
}

/// The length an `mvhd` body gives: its duration in its time scale.
fn movie_duration(mvhd: &[u8]) -> Option<Duration> {
    // All ones in the duration's width says "not known": 32 bits in version 0, 64 in
    // version 1 (where 32 ones are a length like any other).
    let (scale, units, unknown) = match mvhd.first()? {
        0 => (
            u32_at(mvhd, 12)?,
            u64::from(u32_at(mvhd, 16)?),
            u64::from(u32::MAX),
        ),
        1 => (u32_at(mvhd, 20)?, u64_at(mvhd, 24)?, u64::MAX),
        _ => return None,
    };
    if scale == 0 || units == unknown {
        return None;
    }
    let millis = u128::from(units) * 1000 / u128::from(scale);
    let time = Duration::from_millis(u64::try_from(millis).ok()?);
    (!time.is_zero()).then_some(time)
}

/// What the first video track says of itself.
#[derive(Default)]
struct VideoTrack {
    codec: Option<[u8; 4]>,
    width: u32,
    height: u32,
    hdr: Option<Hdr>,
}

/// A `trak` body's codec, shown size and colours, if it is a video track.
fn video_track(trak: &[u8]) -> Option<VideoTrack> {
    let mdia = media(trak, b"vide")?;
    let (width, height) = child(trak, b"tkhd").and_then(shown_size).unwrap_or((0, 0));
    Some(VideoTrack {
        codec: sample_codec(mdia),
        width,
        height,
        hdr: first_entry(mdia).and_then(hdr_colours),
    })
}

/// A `trak` body's `mdia` box, if its handler is `handler` (`vide`, `soun`, ...).
fn media<'a>(trak: &'a [u8], handler: &[u8; 4]) -> Option<&'a [u8]> {
    let mdia = child(trak, b"mdia")?;
    (child(mdia, b"hdlr")?.get(8..12)? == handler).then_some(mdia)
}

/// The type of the first sample entry of an `mdia` body (its codec).
fn sample_codec(mdia: &[u8]) -> Option<[u8; 4]> {
    first_sample(mdia).map(|(kind, _)| kind)
}

/// The body of the first sample entry of an `mdia` body.
fn first_entry(mdia: &[u8]) -> Option<&[u8]> {
    first_sample(mdia).map(|(_, body)| body)
}

/// The first sample entry of an `mdia` body, as its type and its body. The count of
/// entries (after the version and the flags) must say there is one, and the entry after
/// it must be a whole box.
fn first_sample(mdia: &[u8]) -> Option<([u8; 4], &[u8])> {
    let stsd = descend(mdia, &[b"minf", b"stbl", b"stsd"])?;
    if u32_at(stsd, 4)? == 0 {
        return None;
    }
    let (kind, header, size) = box_at(stsd, 8)?;
    Some((kind, stsd.get(8 + header..8 + size)?))
}

/// The HDR transfer function a visual sample entry's `colr` boxes give, if one does.
/// Colours as code points: `nclx` (ISO) or `nclc` (QuickTime), each with the colour
/// primaries, then the transfer function, then the matrix, 16 bits each. A colour
/// profile (`rICC`, `prof`), which may come before them, or no box at all: not HDR.
fn hdr_colours(entry: &[u8]) -> Option<Hdr> {
    boxes(entry.get(VISUAL_ENTRY..)?)
        .filter(|(kind, _)| kind == b"colr")
        .find_map(|(_, colr)| {
            if !matches!(colr.get(..4), Some(b"nclx" | b"nclc")) {
                return None;
            }
            match u16::from_be_bytes(colr.get(6..8)?.try_into().ok()?) {
                PQ => Some(Hdr::Pq),
                HLG => Some(Hdr::Hlg),
                _ => None,
            }
        })
}

/// The bodies of a file's `ftyp` box (which must come first) and its `moov` box, found
/// by stepping from box to box; `None` as for [`Movie::read_from`].
#[cfg(any(not(target_family = "wasm"), test))]
fn ftyp_and_moov(file: &mut (impl Read + Seek)) -> Option<(Vec<u8>, Vec<u8>)> {
    let end = file.seek(SeekFrom::End(0)).ok()?;
    let (kind, header, size) = header_at(file, 0, end)?;
    if kind != *b"ftyp" {
        return None;
    }
    let ftyp = read_body(file, header, size - header, MAX_FTYP)?;
    let mut at = size;
    for _ in 0..MAX_BOXES {
        let (kind, header, size) = header_at(file, at, end)?;
        if kind == *b"moov" {
            let moov = read_body(file, at + header, size - header, MAX_MOOV)?;
            return Some((ftyp, moov));
        }
        at += size;
    }
    None
}

/// The box starting at `at` of a file `end` bytes long: its type, the length of its
/// header and its whole size; `None` when it does not fit (as [`box_at`]).
#[cfg(any(not(target_family = "wasm"), test))]
fn header_at(file: &mut (impl Read + Seek), at: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
    let rest = end.checked_sub(at)?;
    let mut head = [0; 16];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(head.get_mut(..8)?).ok()?;
    // A 64-bit size follows the type.
    let read = if head.starts_with(&1u32.to_be_bytes()) {
        file.read_exact(head.get_mut(8..)?).ok()?;
        16
    } else {
        8
    };
    header(head.get(..read)?, rest)
}

/// The box whose header `head` begins with (its first 8 bytes, or 16 where a 64-bit
/// size follows the type), with `rest` bytes of the file from its start: its type, the
/// length of its header and its whole size; `None` when it does not fit (as
/// [`box_at`]). For a file read box by box, a few bytes at a time.
pub(crate) fn header(head: &[u8], rest: u64) -> Option<([u8; 4], u64, u64)> {
    let size32 = u32::from_be_bytes(head.get(..4)?.try_into().ok()?);
    let kind: [u8; 4] = head.get(4..8)?.try_into().ok()?;
    let (header, size) = match size32 {
        // To the end of the file.
        0 => (8, rest),
        // A 64-bit size after the type.
        1 => (16, u64::from_be_bytes(head.get(8..16)?.try_into().ok()?)),
        size => (8, u64::from(size)),
    };
    (size >= header && size <= rest).then_some((kind, header, size))
}

/// `length` bytes of a file from `at`, unless that is more than `most`.
#[cfg(any(not(target_family = "wasm"), test))]
fn read_body(file: &mut (impl Read + Seek), at: u64, length: u64, most: u64) -> Option<Vec<u8>> {
    if length > most {
        return None;
    }
    let mut body = vec![0; usize::try_from(length).ok()?];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut body).ok()?;
    Some(body)
}

/// The size a `tkhd` body gives (16.16 fixed point), turned a quarter where its matrix
/// turns the picture so.
fn shown_size(tkhd: &[u8]) -> Option<(u32, u32)> {
    // The matrix and the size come after the times, the track's number and duration
    // (wider in version 1), eight reserved bytes and four 16-bit fields.
    let matrix = match tkhd.first()? {
        0 => 40,
        1 => 52,
        _ => return None,
    };
    let size = matrix + 36;
    let width = u32_at(tkhd, size)? >> 16;
    let height = u32_at(tkhd, size + 4)? >> 16;
    // a, b, c, d of the matrix (a row of three 32-bit numbers, then the next): a and d
    // both 0 with b and c not is a quarter (or three-quarter) turn. All four 0, as a
    // careless writer may leave them, is no turn.
    let a = u32_at(tkhd, matrix)?;
    let b = u32_at(tkhd, matrix + 4)?;
    let c = u32_at(tkhd, matrix + 12)?;
    let d = u32_at(tkhd, matrix + 16)?;
    Some(if a == 0 && d == 0 && b != 0 && c != 0 {
        (height, width)
    } else {
        (width, height)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A box of type `kind` around `body`.
    pub(crate) fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn full(version: u8, rest: &[u8]) -> Vec<u8> {
        let mut out = vec![version, 0, 0, 0];
        out.extend_from_slice(rest);
        out
    }

    fn mvhd(scale: u32, units: u32) -> Vec<u8> {
        let mut rest = vec![0; 8];
        rest.extend_from_slice(&scale.to_be_bytes());
        rest.extend_from_slice(&units.to_be_bytes());
        rest.extend_from_slice(&[0; 80]);
        bx(b"mvhd", &full(0, &rest))
    }

    /// 1 in the matrix's 16.16 fixed point.
    const ONE: u32 = 0x0001_0000;

    /// The identity matrix, or a quarter turn.
    fn tkhd(width: u32, height: u32, turned: bool) -> Vec<u8> {
        let matrix = if turned {
            [0, ONE, ONE.wrapping_neg(), 0]
        } else {
            [ONE, 0, 0, ONE]
        };
        tkhd_with(width, height, matrix)
    }

    /// A track header with `a`, `b`, `c`, `d` of its matrix.
    fn tkhd_with(width: u32, height: u32, [a, b, c, d]: [u32; 4]) -> Vec<u8> {
        let mut rest = vec![0; 20 + 8 + 8];
        for value in [a, b, 0, c, d, 0, 0, 0, 0x4000_0000] {
            rest.extend_from_slice(&value.to_be_bytes());
        }
        rest.extend_from_slice(&(width << 16).to_be_bytes());
        rest.extend_from_slice(&(height << 16).to_be_bytes());
        bx(b"tkhd", &full(0, &rest))
    }

    fn trak(handler: &[u8; 4], codec: &[u8; 4], width: u32, height: u32, turned: bool) -> Vec<u8> {
        trak_with(handler, &entry(codec, &[]), width, height, turned)
    }

    /// A sample entry with the boxes `inside` after its fixed fields.
    fn entry(codec: &[u8; 4], inside: &[u8]) -> Vec<u8> {
        let mut body = vec![0; VISUAL_ENTRY];
        body.extend_from_slice(inside);
        bx(codec, &body)
    }

    /// A `colr` box of `kind` with BT.2020 primaries and matrix and this transfer
    /// function (and, for `nclx`, the range flag).
    fn colr(kind: &[u8; 4], transfer: u16) -> Vec<u8> {
        let mut body = kind.to_vec();
        for value in [9, transfer, 9] {
            body.extend_from_slice(&u16::to_be_bytes(value));
        }
        if kind == b"nclx" {
            body.push(0);
        }
        bx(b"colr", &body)
    }

    fn trak_with(
        handler: &[u8; 4],
        entry: &[u8],
        width: u32,
        height: u32,
        turned: bool,
    ) -> Vec<u8> {
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(handler);
        hdlr.extend_from_slice(&[0; 13]);
        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend_from_slice(entry);
        let stbl = bx(b"stbl", &bx(b"stsd", &full(0, &stsd)));
        let minf = bx(b"minf", &stbl);
        let mut mdia = bx(b"hdlr", &full(0, &hdlr));
        mdia.extend_from_slice(&minf);
        let mut body = tkhd(width, height, turned);
        body.extend_from_slice(&bx(b"mdia", &mdia));
        bx(b"trak", &body)
    }

    fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let mut body = major.to_vec();
        body.extend_from_slice(&0x200u32.to_be_bytes());
        for brand in compatible {
            body.extend_from_slice(*brand);
        }
        bx(b"ftyp", &body)
    }

    /// A file as an iPhone writes it: `ftyp`, `wide`, `mdat`, then `moov` with an audio
    /// track (AAC) before the video track, and `mdat` before `moov` (as the camera
    /// writes).
    pub(crate) fn iphone_mov(codec: &[u8; 4], turned: bool) -> Vec<u8> {
        quicktime_mov(codec, &[b"mp4a"], turned)
    }

    /// [`iphone_mov`] with these sound tracks (their codecs), in this order.
    pub(crate) fn quicktime_mov(codec: &[u8; 4], sounds: &[&[u8; 4]], turned: bool) -> Vec<u8> {
        let mut file = ftyp(b"qt  ", &[b"qt  "]);
        file.extend_from_slice(&bx(b"wide", &[]));
        file.extend_from_slice(&bx(b"mdat", &[0x5a; 64]));
        let mut moov = mvhd(600, 600 * 75 / 10);
        for sound in sounds {
            moov.extend_from_slice(&trak(b"soun", sound, 0, 0, false));
        }
        moov.extend_from_slice(&trak(b"vide", codec, 1920, 1080, turned));
        file.extend_from_slice(&bx(b"moov", &moov));
        file
    }

    /// An iPhone's HDR video: as [`iphone_mov`], with the video's sample entry holding
    /// `inside` (its `hvcC`, `colr` and so on).
    pub(crate) fn iphone_hdr_mov(inside: &[u8]) -> Vec<u8> {
        let mut file = ftyp(b"qt  ", &[b"qt  "]);
        file.extend_from_slice(&bx(b"mdat", &[0x5a; 64]));
        let mut moov = mvhd(600, 600 * 3);
        moov.extend_from_slice(&trak(b"soun", b"mp4a", 0, 0, false));
        let entry = entry(b"hvc1", inside);
        moov.extend_from_slice(&trak_with(b"vide", &entry, 1920, 1080, true));
        file.extend_from_slice(&bx(b"moov", &moov));
        file
    }

    /// The boxes of an iPhone's HDR sample entry, with this `colr`.
    fn hdr_entry(colr: &[u8]) -> Vec<u8> {
        let mut inside = bx(b"hvcC", &[1; 23]);
        inside.extend_from_slice(colr);
        inside.extend_from_slice(&bx(b"pasp", &[0, 0, 0, 1, 0, 0, 0, 1]));
        inside
    }

    #[test]
    fn an_iphone_mov_is_read() {
        let movie = Movie::read(&iphone_mov(b"hvc1", true)).unwrap();
        assert_eq!(
            movie,
            Movie {
                quicktime: true,
                codec: Some(*b"hvc1"),
                width: 1080,
                height: 1920,
                duration: Some(Duration::from_millis(7500)),
                hdr: None,
                audio: Some(*b"mp4a"),
                mp4_sound: true,
            }
        );
        assert!(movie.mp4_in_all_but_brand());
        assert!(movie.hevc());
        assert!(Movie::read(&iphone_mov(b"hev1", true)).unwrap().hevc());

        let h264 = Movie::read(&iphone_mov(b"avc1", false)).unwrap();
        assert_eq!((h264.width, h264.height), (1920, 1080));
        assert!(h264.mp4_in_all_but_brand());
        assert!(!h264.hevc());

        // ProRes stays QuickTime.
        let prores = Movie::read(&iphone_mov(b"apcn", false)).unwrap();
        assert!(!prores.mp4_in_all_but_brand());
    }

    #[test]
    fn the_brand_is_rewritten_in_place_and_nothing_else_moves() {
        let original = iphone_mov(b"avc1", true);
        let mut file = original.clone();
        assert!(quicktime_to_mp4(&mut file));
        assert_eq!(file.len(), original.len());
        // Only the brands changed: major `mp42`, minor 0, compatible `isom`.
        assert_eq!(&file[8..20], b"mp42\0\0\0\0isom");
        assert_eq!(file[20..], original[20..]);
        let movie = Movie::read(&file).unwrap();
        assert!(!movie.quicktime);
        assert_eq!(movie.codec, Some(*b"avc1"));
        // Done once: an MP4 is not rewritten.
        let before = file.clone();
        assert!(!quicktime_to_mp4(&mut file));
        assert_eq!(file, before);
    }

    #[test]
    fn an_mp4_is_read_and_left_alone() {
        let mut file = ftyp(b"isom", &[b"isom", b"iso2", b"avc1", b"mp41"]);
        let mut moov = mvhd(1000, 2500);
        moov.extend_from_slice(&trak(b"vide", b"avc1", 640, 360, false));
        file.extend_from_slice(&bx(b"moov", &moov));
        let movie = Movie::read(&file).unwrap();
        assert!(!movie.quicktime);
        assert_eq!(movie.duration, Some(Duration::from_millis(2500)));
        assert_eq!((movie.width, movie.height), (640, 360));
        assert!(!movie.mp4_in_all_but_brand());
        assert!(!quicktime_to_mp4(&mut file));
    }

    #[test]
    fn a_64_bit_size_and_a_box_to_the_end_are_read() {
        let mut file = ftyp(b"qt  ", &[]);
        // `mdat` with a 64-bit size.
        file.extend_from_slice(&1u32.to_be_bytes());
        file.extend_from_slice(b"mdat");
        file.extend_from_slice(&(16u64 + 4).to_be_bytes());
        file.extend_from_slice(&[0; 4]);
        // `moov` running to the end of the file (size 0).
        let mut moov = mvhd(90_000, 90_000 * 3);
        moov.extend_from_slice(&trak(b"vide", b"avc1", 320, 240, false));
        file.extend_from_slice(&0u32.to_be_bytes());
        file.extend_from_slice(b"moov");
        file.extend_from_slice(&moov);
        let movie = Movie::read(&file).unwrap();
        assert_eq!(movie.duration, Some(Duration::from_secs(3)));
        assert_eq!(movie.codec, Some(*b"avc1"));
        // A QuickTime brand with no compatible brands is rewritten too.
        assert!(quicktime_to_mp4(&mut file));
        assert_eq!(&file[8..16], b"mp42\0\0\0\0");
    }

    #[test]
    fn what_does_not_add_up_is_no_movie_and_never_panics() {
        let file = iphone_mov(b"hvc1", false);
        // Cut anywhere: never a panic; with `moov` cut off, no movie.
        for end in 0..file.len() {
            let cut = &file[..end];
            let _ = Movie::read(cut);
            let mut copy = cut.to_vec();
            let _ = quicktime_to_mp4(&mut copy);
        }
        assert_eq!(Movie::read(&file[..file.len() - 1]), None);
        // Not an ISO media file.
        assert_eq!(Movie::read(b"OggS\0\x02 not a movie"), None);
        assert_eq!(Movie::read(&[]), None);
        // A box claiming more than there is, or less than its header.
        let mut lying = ftyp(b"qt  ", &[b"qt  "]);
        lying.extend_from_slice(&u32::MAX.to_be_bytes());
        lying.extend_from_slice(b"moov");
        assert_eq!(Movie::read(&lying), None);
        let mut short = ftyp(b"qt  ", &[]);
        short.extend_from_slice(&4u32.to_be_bytes());
        short.extend_from_slice(b"moov");
        assert_eq!(Movie::read(&short), None);
        // Every byte of a movie's header garbled, one at a time: never a panic.
        for at in 0..file.len() {
            let mut garbled = file.clone();
            garbled[at] ^= 0xff;
            let _ = Movie::read(&garbled);
        }
        // `ftyp` must come first.
        let mut late = bx(b"wide", &[]);
        late.extend_from_slice(&file);
        assert_eq!(Movie::read(&late), None);
    }

    /// A real file from ffmpeg, made as a phone makes one (QuickTime, HEVC as `hvc1`,
    /// AAC, frames turned a quarter by the matrix), is read right and made an MP4 that
    /// ffmpeg still reads and decodes whole. Runs where ffmpeg can make HEVC (the build
    /// machine's gate); elsewhere it says so and checks nothing.
    #[test]
    fn a_real_quicktime_file_becomes_an_mp4_that_still_plays() {
        use std::process::Command;

        let encoders = Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .output();
        if !encoders.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("libx265")) {
            eprintln!("skipped: no ffmpeg with libx265 here");
            return;
        }
        let dir = crate::upload::tests::Scratch::new("real-mov");
        let mov = dir.0.join("phone.mov");
        let made = Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-nostdin", "-noautorotate"])
            .args(["-display_rotation", "90", "-f", "lavfi"])
            .args(["-i", "testsrc=size=320x240:rate=30:duration=2"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
            .args([
                "-c:v",
                "libx265",
                "-x265-params",
                "log-level=error",
                "-tag:v",
                "hvc1",
            ])
            .args(["-c:a", "aac", "-shortest", "-f", "mov"])
            .arg(&mov)
            .status()
            .unwrap();
        assert!(made.success());
        let mut data = std::fs::read(&mov).unwrap();
        let movie = Movie::read(&data).unwrap();
        assert!(movie.quicktime);
        assert_eq!(movie.codec, Some(*b"hvc1"));
        assert_eq!((movie.width, movie.height), (240, 320));
        assert_eq!(movie.duration, Some(Duration::from_secs(2)));
        assert!(movie.mp4_in_all_but_brand());
        assert!(movie.hevc() && movie.hdr.is_none());
        assert_eq!(movie.audio, Some(*b"mp4a"));
        let mut file = std::fs::File::open(&mov).unwrap();
        assert_eq!(Movie::read_from(&mut file), Some(movie));

        assert!(quicktime_to_mp4(&mut data));
        let mp4 = dir.0.join("phone.mp4");
        std::fs::write(&mp4, &data).unwrap();
        let brand = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "format_tags=major_brand"])
            .args(["-of", "default=noprint_wrappers=1:nokey=1"])
            .arg(&mp4)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&brand.stdout).trim(), "mp42");
        let decoded = Command::new("ffmpeg")
            .args(["-v", "error", "-nostdin", "-xerror", "-i"])
            .arg(&mp4)
            .args(["-f", "null", "-"])
            .output()
            .unwrap();
        assert!(
            decoded.status.success(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
        assert!(
            decoded.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&decoded.stderr)
        );
    }

    #[test]
    fn hdr_is_told_by_the_colour_box_of_the_video() {
        let hdr = |colr: &[u8]| Movie::read(&iphone_hdr_mov(&hdr_entry(colr))).unwrap().hdr;
        // HLG (an iPhone's) and PQ, as code points in either form.
        assert_eq!(hdr(&colr(b"nclx", HLG)), Some(Hdr::Hlg));
        assert_eq!(hdr(&colr(b"nclx", PQ)), Some(Hdr::Pq));
        assert_eq!(hdr(&colr(b"nclc", HLG)), Some(Hdr::Hlg));
        assert_eq!(hdr(&colr(b"nclc", PQ)), Some(Hdr::Pq));
        // BT.709 and the rest: not HDR.
        for transfer in [0, 1, 6, 13, 14, 15, 17, 0xffff] {
            assert_eq!(hdr(&colr(b"nclx", transfer)), None, "{transfer}");
        }
        // A colour profile, or no colours at all.
        let mut profile = b"rICC".to_vec();
        profile.extend_from_slice(&[0, 9, 0, 16, 0, 9]);
        let profile = bx(b"colr", &profile);
        assert_eq!(hdr(&profile), None);
        assert_eq!(hdr(&[]), None);
        // A box too short to hold the transfer function.
        let short = bx(b"colr", b"nclx\0\x09\0");
        assert_eq!(hdr(&short), None);
        // Code points after a profile, or after a box too short, count too.
        for first in [&profile, &short] {
            let mut both = first.clone();
            both.extend_from_slice(&colr(b"nclx", HLG));
            assert_eq!(hdr(&both), Some(Hdr::Hlg));
        }
        // The whole movie is read as ever, the colour box first in the entry too.
        let movie = Movie::read(&iphone_hdr_mov(&colr(b"nclx", HLG))).unwrap();
        assert!(movie.hdr.is_some() && movie.hevc() && movie.mp4_in_all_but_brand());
        assert_eq!((movie.width, movie.height), (1080, 1920));
        assert_eq!(movie.duration, Some(Duration::from_secs(3)));
        // Only the video's colours count: the same box in the audio's entry says
        // nothing.
        let mut file = ftyp(b"isom", &[]);
        let mut moov = mvhd(1000, 1000);
        moov.extend_from_slice(&trak_with(
            b"soun",
            &entry(b"mp4a", &colr(b"nclx", PQ)),
            0,
            0,
            false,
        ));
        moov.extend_from_slice(&trak(b"vide", b"hvc1", 640, 360, false));
        file.extend_from_slice(&bx(b"moov", &moov));
        assert_eq!(Movie::read(&file).unwrap().hdr, None);
    }

    #[test]
    fn bad_colours_never_panic() {
        let file = iphone_hdr_mov(&hdr_entry(&colr(b"nclx", HLG)));
        for end in 0..file.len() {
            let _ = Movie::read(&file[..end]);
        }
        for at in 0..file.len() {
            let mut garbled = file.clone();
            garbled[at] ^= 0xff;
            let _ = Movie::read(&garbled);
            garbled[at] = 0;
            let _ = Movie::read(&garbled);
        }
        // An entry shorter than its fixed fields, a `colr` claiming more than it holds.
        let mut short = Vec::new();
        short.extend_from_slice(&bx(b"hvc1", &[0; 40]));
        let mut moov = mvhd(600, 600);
        moov.extend_from_slice(&trak_with(b"vide", &short, 2, 2, false));
        let mut file = ftyp(b"isom", &[]);
        file.extend_from_slice(&bx(b"moov", &moov));
        let movie = Movie::read(&file).unwrap();
        assert_eq!(movie.hdr, None);
        assert_eq!(movie.codec, Some(*b"hvc1"));
        let mut lying = 200u32.to_be_bytes().to_vec();
        lying.extend_from_slice(b"colrnclx");
        assert_eq!(Movie::read(&iphone_hdr_mov(&lying)).unwrap().hdr, None);
    }

    /// Counts what is read of a file, to show that the media data is stepped over.
    struct Counted<'a> {
        file: std::io::Cursor<&'a [u8]>,
        read: usize,
    }

    impl Read for Counted<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.file.read(buf)?;
            self.read += n;
            Ok(n)
        }
    }

    impl Seek for Counted<'_> {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(to)
        }
    }

    fn read_from(file: &[u8]) -> Option<Movie> {
        Movie::read_from(&mut std::io::Cursor::new(file))
    }

    #[test]
    fn a_file_is_read_by_seeking_as_it_is_in_memory() {
        let files = [
            iphone_mov(b"hvc1", true),
            iphone_mov(b"avc1", false),
            iphone_hdr_mov(&hdr_entry(&colr(b"nclx", HLG))),
        ];
        for file in &files {
            assert!(read_from(file).is_some());
            assert_eq!(read_from(file), Movie::read(file));
            // Cut anywhere, garbled anywhere: the same answer, and no panic.
            for end in 0..file.len() {
                assert_eq!(read_from(&file[..end]), Movie::read(&file[..end]), "{end}");
            }
            for at in 0..file.len() {
                let mut garbled = file.clone();
                garbled[at] ^= 0xff;
                assert_eq!(read_from(&garbled), Movie::read(&garbled), "{at}");
            }
        }

        // Ten megabytes of media data, `moov` after them: only a few hundred bytes are
        // read.
        let mut file = ftyp(b"qt  ", &[b"qt  "]);
        file.extend_from_slice(&1u32.to_be_bytes());
        file.extend_from_slice(b"mdat");
        file.extend_from_slice(&(16u64 + 10_000_000).to_be_bytes());
        file.resize(file.len() + 10_000_000, 0x5a);
        let mut moov = mvhd(600, 1200);
        moov.extend_from_slice(&trak(b"vide", b"hvc1", 320, 240, false));
        file.extend_from_slice(&0u32.to_be_bytes());
        file.extend_from_slice(b"moov");
        file.extend_from_slice(&moov);
        let mut counted = Counted {
            file: std::io::Cursor::new(&file),
            read: 0,
        };
        let movie = Movie::read_from(&mut counted).unwrap();
        assert_eq!(Some(movie), Movie::read(&file));
        assert!(movie.hevc());
        assert!(counted.read < 1000, "{} bytes read", counted.read);

        // A `moov` larger than is believed of a phone is no movie; nor is a file of
        // nothing but boxes to step over.
        let mut huge = ftyp(b"isom", &[]);
        huge.extend_from_slice(&1u32.to_be_bytes());
        huge.extend_from_slice(b"moov");
        huge.extend_from_slice(&(16 + MAX_MOOV + 1).to_be_bytes());
        huge.resize(huge.len() + MAX_MOOV as usize + 1, 0);
        assert_eq!(read_from(&huge), None);
        let mut many = ftyp(b"isom", &[]);
        for _ in 0..MAX_BOXES {
            many.extend_from_slice(&bx(b"free", &[]));
        }
        let mut moov = mvhd(600, 1200);
        moov.extend_from_slice(&trak(b"vide", b"hvc1", 320, 240, false));
        many.extend_from_slice(&bx(b"moov", &moov));
        assert!(Movie::read(&many).is_some());
        assert_eq!(read_from(&many), None);
        // A file that cannot be read is no movie either.
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("broken"))
            }
        }
        impl Seek for Broken {
            fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
                Ok(64)
            }
        }
        assert_eq!(Movie::read_from(&mut Broken), None);
    }

    #[test]
    fn an_unknown_length_is_none() {
        assert_eq!(movie_duration(&full(0, &[0; 20])), None);
        let mut unknown = vec![0; 8];
        unknown.extend_from_slice(&600u32.to_be_bytes());
        unknown.extend_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(movie_duration(&full(0, &unknown)), None);
        assert_eq!(movie_duration(&full(2, &[0; 40])), None);
    }

    #[test]
    fn in_version_1_only_64_ones_are_an_unknown_length() {
        // The times are 64 bits wide, and so is the duration.
        let mvhd = |scale: u32, units: u64| {
            let mut rest = vec![0; 16];
            rest.extend_from_slice(&scale.to_be_bytes());
            rest.extend_from_slice(&units.to_be_bytes());
            rest.extend_from_slice(&[0; 80]);
            full(1, &rest)
        };
        assert_eq!(
            movie_duration(&mvhd(1000, 2500)),
            Some(Duration::from_millis(2500))
        );
        // 32 ones are a length (some 83 days at 600 a second).
        assert_eq!(
            movie_duration(&mvhd(600, u64::from(u32::MAX))),
            Some(Duration::from_millis(7_158_278_825))
        );
        assert_eq!(movie_duration(&mvhd(600, u64::MAX)), None);
        assert_eq!(movie_duration(&mvhd(0, 2500)), None);
    }

    #[test]
    fn only_a_real_quarter_turn_swaps_the_size() {
        let shown = |matrix| shown_size(child(&tkhd_with(1920, 1080, matrix), b"tkhd").unwrap());
        let minus = ONE.wrapping_neg();
        assert_eq!(shown([ONE, 0, 0, ONE]), Some((1920, 1080)));
        assert_eq!(shown([0, ONE, minus, 0]), Some((1080, 1920)));
        assert_eq!(shown([0, minus, ONE, 0]), Some((1080, 1920)));
        // Upside down is no quarter turn.
        assert_eq!(shown([minus, 0, 0, minus]), Some((1920, 1080)));
        // A matrix left all zeros, or half of one, turns nothing.
        assert_eq!(shown([0, 0, 0, 0]), Some((1920, 1080)));
        assert_eq!(shown([0, ONE, 0, 0]), Some((1920, 1080)));
        assert_eq!(shown([0, 0, minus, 0]), Some((1920, 1080)));
    }

    #[test]
    fn a_sample_description_must_list_a_whole_entry() {
        // An `mdia` body down to its `stsd`, whose body after the version and flags is
        // `listed`.
        let mdia = |listed: &[u8]| bx(b"minf", &bx(b"stbl", &bx(b"stsd", &full(0, listed))));
        let mut whole = 1u32.to_be_bytes().to_vec();
        whole.extend_from_slice(&entry(b"avc1", &[]));
        assert_eq!(sample_codec(&mdia(&whole)), Some(*b"avc1"));
        assert_eq!(
            first_entry(&mdia(&whole)).map(<[u8]>::len),
            Some(VISUAL_ENTRY)
        );
        // None counted, though an entry's bytes follow.
        let mut none = whole.clone();
        none[..4].copy_from_slice(&0u32.to_be_bytes());
        // An entry cut short: it claims more than is there, or not even its header is.
        let cut = &whole[..4 + 8 + 10];
        let stub = &whole[..4 + 6];
        for listed in [&none[..], cut, stub, &whole[..4]] {
            assert_eq!(sample_codec(&mdia(listed)), None, "{listed:?}");
            assert_eq!(first_entry(&mdia(listed)), None, "{listed:?}");
        }
        // As a file: no codec, so no MP4 made of it.
        let mut file = ftyp(b"qt  ", &[b"qt  "]);
        let mut moov = mvhd(600, 600);
        let mut trak = tkhd(1920, 1080, false);
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(b"vide");
        hdlr.extend_from_slice(&[0; 13]);
        let mut inside = bx(b"hdlr", &full(0, &hdlr));
        inside.extend_from_slice(&mdia(&none));
        trak.extend_from_slice(&bx(b"mdia", &inside));
        moov.extend_from_slice(&bx(b"trak", &trak));
        file.extend_from_slice(&bx(b"moov", &moov));
        let movie = Movie::read(&file).unwrap();
        assert_eq!(movie.codec, None);
        assert!(!movie.mp4_in_all_but_brand());
    }

    #[test]
    fn quicktime_with_sound_an_mp4_does_not_hold_stays_quicktime() {
        let read =
            |sounds: &[&[u8; 4]]| Movie::read(&quicktime_mov(b"avc1", sounds, false)).unwrap();
        // A camera's or a Mac's PCM, in its many forms, and QuickTime's own MP3 entry.
        for sound in [
            b"lpcm", b"sowt", b"twos", b"in24", b"in32", b"fl32", b"raw ", b".mp3",
        ] {
            let movie = read(&[sound]);
            assert_eq!(movie.audio, Some(*sound));
            assert!(!movie.mp4_in_all_but_brand(), "{sound:?}");
            // First, before one an MP4 holds: what is played is what counts.
            assert!(!read(&[sound, b"mp4a"]).mp4_in_all_but_brand(), "{sound:?}");
        }
        // What an MP4 holds, or no sound at all.
        for sound in [b"mp4a", b"ac-3", b"ec-3", b"Opus", b"fLaC"] {
            assert!(read(&[sound]).mp4_in_all_but_brand(), "{sound:?}");
        }
        let silent = read(&[]);
        assert_eq!(silent.audio, None);
        assert!(silent.mp4_sound && silent.mp4_in_all_but_brand());
        // An iPhone 16's: AAC, then its spatial sound, which players pass over.
        let spatial = read(&[b"mp4a", b"apac"]);
        assert_eq!(spatial.audio, Some(*b"mp4a"));
        assert!(spatial.mp4_in_all_but_brand());
        // A sound track whose entry cannot be read is no sound an MP4 is known to hold.
        let mut file = ftyp(b"qt  ", &[b"qt  "]);
        let mut moov = mvhd(600, 600);
        moov.extend_from_slice(&trak_with(b"soun", &[], 0, 0, false));
        moov.extend_from_slice(&trak(b"vide", b"avc1", 1920, 1080, false));
        file.extend_from_slice(&bx(b"moov", &moov));
        let movie = Movie::read(&file).unwrap();
        assert_eq!((movie.audio, movie.mp4_sound), (None, false));
        assert!(!movie.mp4_in_all_but_brand());
    }

    #[test]
    fn numbers_past_the_end_are_none_however_far() {
        let data = [7; 16];
        assert_eq!(u32_at(&data, 12), Some(0x0707_0707));
        assert_eq!(u64_at(&data, 8), Some(0x0707_0707_0707_0707));
        for at in [13, 100, usize::MAX - 7, usize::MAX - 3, usize::MAX] {
            assert_eq!(u32_at(&data, at), None, "{at}");
            assert_eq!(u64_at(&data, at), None, "{at}");
        }
    }
}
