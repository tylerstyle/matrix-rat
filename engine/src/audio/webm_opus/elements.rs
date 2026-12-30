//! Reading WebM: elements with their lengths, the track with the sound, and the packets of a block.
//! The bytes may be anybody's, so every length is checked against what is there.

use super::RemuxError;
use super::opus::opus_packet_samples;

/// Maximum recursion / EBML header elements visited while parsing metadata.
pub(super) const MAX_TRACKS: usize = 64;

// EBML / Matroska element IDs (with leading VINT marker bit preserved).
pub(super) const ID_EBML: u32 = 0x1A45_DFA3;

const ID_DOC_TYPE: u32 = 0x4282;

pub(super) const ID_VOID: u32 = 0xEC;

pub(super) const ID_CRC32: u32 = 0xBF;

pub(super) const ID_SEGMENT: u32 = 0x1853_8067;

pub(super) const ID_SEEK_HEAD: u32 = 0x114D_9B74;

pub(super) const ID_INFO: u32 = 0x1549_A966;

pub(super) const ID_TRACKS: u32 = 0x1654_AE6B;

pub(super) const ID_TRACK_ENTRY: u32 = 0xAE;

const ID_TRACK_NUMBER: u32 = 0xD7;

const ID_TRACK_TYPE: u32 = 0x83;

const ID_CODEC_ID: u32 = 0x86;

const ID_CODEC_PRIVATE: u32 = 0x63A2;

const ID_CODEC_DELAY: u32 = 0x56AA;

const ID_AUDIO: u32 = 0xE1;

const ID_SAMPLING_FREQ: u32 = 0xB5;

const ID_CHANNELS: u32 = 0x9F;

pub(super) const ID_CLUSTER: u32 = 0x1F43_B675;

pub(super) const ID_SIMPLE_BLOCK: u32 = 0xA3;

pub(super) const ID_BLOCK_GROUP: u32 = 0xA0;

pub(super) const ID_BLOCK: u32 = 0xA1;

pub(super) const ID_DISCARD_PADDING: u32 = 0x75A2;

pub(super) const ID_CUES: u32 = 0x1C53_BB6B;

pub(super) const ID_TAGS: u32 = 0x1254_C367;

pub(super) const ID_CHAPTERS: u32 = 0x1043_A770;

pub(super) const ID_ATTACHMENTS: u32 = 0x1941_A469;

const TRACK_TYPE_AUDIO: u64 = 2;

pub(super) struct OpusTrack<'a> {
    pub(super) number: u64,
    pub(super) codec_private: Option<&'a [u8]>,
    pub(super) codec_delay_ns: u64,
    pub(super) sampling_freq: Option<f64>,
    pub(super) channels: Option<u64>,
}

pub(super) fn check_ebml_header(header: &[u8]) -> Result<(), RemuxError> {
    let mut pos = 0usize;
    while pos < header.len() {
        let (id, size, start) = read_element_header(header, pos)?;
        let end = known_end(start, size, header.len())?;
        if id == ID_DOC_TYPE {
            let raw = trim_nul(span(header, start, end)?);
            if raw != b"webm" && raw != b"matroska" {
                return Err(RemuxError::Malformed);
            }
        }
        pos = end;
    }
    Ok(())
}

pub(super) fn is_segment_boundary(id: u32) -> bool {
    matches!(
        id,
        ID_EBML
            | ID_SEGMENT
            | ID_SEEK_HEAD
            | ID_INFO
            | ID_TRACKS
            | ID_CLUSTER
            | ID_CUES
            | ID_TAGS
            | ID_CHAPTERS
            | ID_ATTACHMENTS
    )
}

pub(super) fn known_end_scoped(
    start: usize,
    size: Option<u64>,
    limit: usize,
    declared_limit: Option<usize>,
) -> Result<usize, ReadErr> {
    let len = size
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(ReadErr::Malformed)?;
    let end = start.checked_add(len).ok_or(ReadErr::Malformed)?;
    if declared_limit.is_some_and(|declared| end > declared) {
        return Err(ReadErr::Malformed);
    }
    if end > limit {
        return Err(ReadErr::Truncated);
    }
    Ok(end)
}

pub(super) fn parse_track_entry(entry: &[u8]) -> Result<Option<OpusTrack<'_>>, RemuxError> {
    let mut number: Option<u64> = None;
    let mut track_type: Option<u64> = None;
    let mut codec_id: Option<&[u8]> = None;
    let mut codec_private: Option<&[u8]> = None;
    let mut codec_delay_ns: u64 = 0;
    let mut sampling_freq: Option<f64> = None;
    let mut channels: Option<u64> = None;

    let mut pos = 0usize;
    while pos < entry.len() {
        let (id, size, start) = read_element_header(entry, pos)?;
        let end = known_end(start, size, entry.len())?;
        let data = span(entry, start, end)?;
        match id {
            ID_TRACK_NUMBER => number = Some(read_uint(data)?),
            ID_TRACK_TYPE => track_type = Some(read_uint(data)?),
            ID_CODEC_ID => codec_id = Some(trim_nul(data)),
            ID_CODEC_PRIVATE => codec_private = Some(data),
            ID_CODEC_DELAY => codec_delay_ns = read_uint(data)?,
            ID_AUDIO => {
                let mut apos = 0usize;
                while apos < data.len() {
                    let (aid, asize, astart) = read_element_header(data, apos)?;
                    let aend = known_end(astart, asize, data.len())?;
                    let adata = span(data, astart, aend)?;
                    match aid {
                        ID_SAMPLING_FREQ => sampling_freq = Some(read_float(adata)?),
                        ID_CHANNELS => channels = Some(read_uint(adata)?),
                        _ => {}
                    }
                    apos = aend;
                }
            }
            _ => {}
        }
        pos = end;
    }

    if codec_id != Some(b"A_OPUS") {
        return Ok(None);
    }
    if let Some(kind) = track_type
        && kind != TRACK_TYPE_AUDIO
    {
        return Ok(None);
    }
    let number = number.filter(|&n| n > 0).ok_or(RemuxError::Malformed)?;
    Ok(Some(OpusTrack {
        number,
        codec_private,
        codec_delay_ns,
        sampling_freq,
        channels,
    }))
}

/// Parses a Matroska `SimpleBlock` or `Block`, calling `on_frame(frame, samples)` for
/// each Opus packet belonging to `track_num`. Returns `true` if at least one packet
/// matched `track_num`.
pub(super) fn extract_block_with<'a>(
    block: &'a [u8],
    track_num: u64,
    mut on_frame: impl FnMut(&'a [u8], u64) -> Result<(), RemuxError>,
) -> Result<bool, RemuxError> {
    let (block_track, used) = read_vint_u64(block)?;
    // Followed by 2-byte big-endian relative timestamp + 1-byte flags.
    let Some((&[_, _, flags], payload)) = block
        .get(used..)
        .and_then(|rest| rest.split_first_chunk::<3>())
    else {
        return Err(RemuxError::Malformed);
    };
    if block_track != track_num {
        return Ok(false);
    }
    let lacing = (flags >> 1) & 0x03;

    let mut push_frame = |frame: &'a [u8]| -> Result<(), RemuxError> {
        let samples = opus_packet_samples(frame)?;
        on_frame(frame, samples)
    };

    match lacing {
        // No lacing: one packet.
        0 => push_frame(payload)?,
        // Xiph lacing.
        1 => {
            let (&count_minus_one, rest) = payload.split_first().ok_or(RemuxError::Malformed)?;
            let count = usize::from(count_minus_one) + 1;
            let mut sizes = Vec::with_capacity(count - 1);
            let mut at = 0usize;
            for _ in 0..count - 1 {
                let mut size = 0usize;
                loop {
                    let &b = rest.get(at).ok_or(RemuxError::Malformed)?;
                    at += 1;
                    size = size
                        .checked_add(usize::from(b))
                        .ok_or(RemuxError::Malformed)?;
                    if b < 255 {
                        break;
                    }
                }
                sizes.push(size);
            }
            slice_laced_frames(tail(rest, at)?, &sizes, push_frame)?;
        }
        // Fixed-size lacing.
        2 => {
            let (&count_minus_one, rest) = payload.split_first().ok_or(RemuxError::Malformed)?;
            let count = usize::from(count_minus_one) + 1;
            if rest.is_empty() || !rest.len().is_multiple_of(count) {
                return Err(RemuxError::Malformed);
            }
            let step = rest.len() / count;
            for chunk in rest.chunks_exact(step) {
                push_frame(chunk)?;
            }
        }
        // EBML lacing.
        3 => {
            let (&count_minus_one, rest) = payload.split_first().ok_or(RemuxError::Malformed)?;
            let count = usize::from(count_minus_one) + 1;
            let mut sizes = Vec::with_capacity(count - 1);
            let mut at = 0usize;
            if count > 1 {
                let (first, used) = read_vint_u64(tail(rest, at)?)?;
                at += used;
                let mut prev = i64::try_from(first).map_err(|_| RemuxError::Malformed)?;
                sizes.push(usize::try_from(prev).map_err(|_| RemuxError::Malformed)?);
                for _ in 1..count - 1 {
                    let (delta, used) = read_vint_s64(tail(rest, at)?)?;
                    at += used;
                    prev = prev.checked_add(delta).ok_or(RemuxError::Malformed)?;
                    if prev < 0 {
                        return Err(RemuxError::Malformed);
                    }
                    sizes.push(usize::try_from(prev).map_err(|_| RemuxError::Malformed)?);
                }
            }
            slice_laced_frames(tail(rest, at)?, &sizes, push_frame)?;
        }
        _ => unreachable!("2-bit mask"),
    }
    Ok(true)
}

fn slice_laced_frames<'a>(
    data: &'a [u8],
    prefix_sizes: &[usize],
    mut push_frame: impl FnMut(&'a [u8]) -> Result<(), RemuxError>,
) -> Result<(), RemuxError> {
    let mut at = 0usize;
    for &size in prefix_sizes {
        let end = at.checked_add(size).ok_or(RemuxError::Malformed)?;
        push_frame(span(data, at, end)?)?;
        at = end;
    }
    push_frame(tail(data, at)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadErr {
    /// Ran out of input bytes mid-header or mid-element (EOF truncation).
    Truncated,
    /// Invalid EBML ID/VINT syntax or overflow (never ignored, even when salvaging).
    Malformed,
}

pub(super) fn read_element_header(
    input: &[u8],
    pos: usize,
) -> Result<(u32, Option<u64>, usize), RemuxError> {
    read_element_header_checked(input, pos).map_err(|err| match err {
        ReadErr::Truncated | ReadErr::Malformed => RemuxError::Malformed,
    })
}

pub(super) fn read_element_header_checked(
    input: &[u8],
    pos: usize,
) -> Result<(u32, Option<u64>, usize), ReadErr> {
    let slice = input.get(pos..).ok_or(ReadErr::Truncated)?;
    let (id, id_len) = read_element_id_checked(slice)?;
    let size_pos = pos.checked_add(id_len).ok_or(ReadErr::Malformed)?;
    let size_slice = input.get(size_pos..).ok_or(ReadErr::Truncated)?;
    let (size, size_len) = read_element_size_checked(size_slice)?;
    let payload_start = size_pos.checked_add(size_len).ok_or(ReadErr::Malformed)?;
    Ok((id, size, payload_start))
}

fn read_element_id_checked(input: &[u8]) -> Result<(u32, usize), ReadErr> {
    let &first = input.first().ok_or(ReadErr::Truncated)?;
    if first == 0 {
        return Err(ReadErr::Malformed);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 {
        return Err(ReadErr::Malformed);
    }
    let mut value = 0u32;
    for &b in input.get(..len).ok_or(ReadErr::Truncated)? {
        value = (value << 8) | u32::from(b);
    }
    // Reserved all-zero or all-one ID payloads (RFC 8794 §5).
    let mask = (1u32 << (7 * len)) - 1;
    let payload = value & mask;
    if payload == 0 || payload == mask {
        return Err(ReadErr::Malformed);
    }
    Ok((value, len))
}

fn read_element_size_checked(input: &[u8]) -> Result<(Option<u64>, usize), ReadErr> {
    let &first = input.first().ok_or(ReadErr::Truncated)?;
    if first == 0 {
        return Err(ReadErr::Malformed);
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 {
        return Err(ReadErr::Malformed);
    }
    let mut value = u64::from(first) & ((1u64 << (8 - len)) - 1);
    for &b in input.get(1..len).ok_or(ReadErr::Truncated)? {
        value = (value << 8) | u64::from(b);
    }
    let unknown_marker = (1u64 << (7 * len)) - 1;
    if value == unknown_marker {
        Ok((None, len))
    } else {
        Ok((Some(value), len))
    }
}

fn read_vint_u64(input: &[u8]) -> Result<(u64, usize), RemuxError> {
    let (value, len) = read_element_size_checked(input).map_err(|err| match err {
        ReadErr::Truncated | ReadErr::Malformed => RemuxError::Malformed,
    })?;
    Ok((value.ok_or(RemuxError::Malformed)?, len))
}

fn read_vint_s64(input: &[u8]) -> Result<(i64, usize), RemuxError> {
    let (raw, len) = read_vint_u64(input)?;
    let bias = (1i64 << (7 * len - 1)) - 1;
    let signed = i64::try_from(raw)
        .map_err(|_| RemuxError::Malformed)?
        .checked_sub(bias)
        .ok_or(RemuxError::Malformed)?;
    Ok((signed, len))
}

/// `data[start..end]`, or `Malformed` where that is not within `data`. The walkers check
/// each end against their limit first; this keeps a mistake there from being a panic.
pub(super) fn span(data: &[u8], start: usize, end: usize) -> Result<&[u8], RemuxError> {
    data.get(start..end).ok_or(RemuxError::Malformed)
}

/// `data[at..]`, or `Malformed` (as [`span`]).
pub(super) fn tail(data: &[u8], at: usize) -> Result<&[u8], RemuxError> {
    data.get(at..).ok_or(RemuxError::Malformed)
}

pub(super) fn known_end(
    start: usize,
    size: Option<u64>,
    limit: usize,
) -> Result<usize, RemuxError> {
    known_end_checked(start, size, limit).map_err(|err| match err {
        ReadErr::Truncated | ReadErr::Malformed => RemuxError::Malformed,
    })
}

fn known_end_checked(start: usize, size: Option<u64>, limit: usize) -> Result<usize, ReadErr> {
    let len = size.ok_or(ReadErr::Malformed)?;
    let len = usize::try_from(len).map_err(|_| ReadErr::Malformed)?;
    let end = start.checked_add(len).ok_or(ReadErr::Malformed)?;
    if end > limit {
        return Err(ReadErr::Truncated);
    }
    Ok(end)
}

fn read_uint(data: &[u8]) -> Result<u64, RemuxError> {
    if data.len() > 8 {
        return Err(RemuxError::Malformed);
    }
    let mut value = 0u64;
    for &b in data {
        value = (value << 8) | u64::from(b);
    }
    Ok(value)
}

pub(super) fn read_sint(data: &[u8]) -> Result<i64, RemuxError> {
    if data.is_empty() {
        return Ok(0);
    }
    if data.len() > 8 {
        return Err(RemuxError::Malformed);
    }
    let negative = data.first().is_some_and(|&b| b & 0x80 != 0);
    let mut value: i64 = if negative { -1 } else { 0 };
    for &b in data {
        value = (value << 8) | i64::from(b);
    }
    Ok(value)
}

fn read_float(data: &[u8]) -> Result<f64, RemuxError> {
    match *data {
        [] => Ok(0.0),
        [a, b, c, d] => Ok(f64::from(f32::from_be_bytes([a, b, c, d]))),
        [a, b, c, d, e, f, g, h] => Ok(f64::from_be_bytes([a, b, c, d, e, f, g, h])),
        _ => Err(RemuxError::Malformed),
    }
}

fn trim_nul(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., 0] = bytes {
        bytes = rest;
    }
    bytes
}
