//! Pure-Rust WebM/Matroska Opus -> Ogg/Opus container remuxer (RFC 8794, RFC 6716,
//! RFC 3533, RFC 7845).
//!
//! Current browsers (Chromium, Firefox, and Safari/iOS WebKit since 18.4) record voice
//! notes from `MediaRecorder` as `audio/webm;codecs=opus`. Matrix clients — notably
//! Element X on iOS — require voice messages to be Ogg/Opus (`audio/ogg`). This module
//! copies the already-encoded Opus packets without re-encoding, constructs clean
//! `OpusHead` and minimal `OpusTags` headers (vendor `"matrix-rat"`, zero browser/device
//! tags), and computes exact 48 kHz granule positions from each packet's RFC 6716 TOC
//! byte (honouring `CodecDelay` and trailing `DiscardPadding`) so every player reports
//! the true duration.

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

use std::fmt;
use std::time::Duration;

/// Ogg/Opus granule clock rate mandated by RFC 7845 §4 (always 48 kHz, regardless of
/// the microphone's input sample rate).
pub const OPUS_CLOCK_HZ: u64 = 48_000;

/// Target maximum decoded samples per Ogg audio page (~1 s, per RFC 7845 §4).
const PAGE_TARGET_SAMPLES: u64 = OPUS_CLOCK_HZ;

/// Fixed deterministic logical bitstream serial (`"MRV1"`). Voice notes hold a single
/// logical stream, so no clock or random state is needed or leaked.
const BITSTREAM_SERIAL: u32 = 0x4D52_5631;

/// Maximum Opus packets accepted in one recording (10 min at 2.5 ms minimum frame is
/// 240,000 packets; typical 20 ms frames are 30,000).
const MAX_PACKETS: usize = 500_000;

/// Maximum recursion / EBML header elements visited while parsing metadata.
const MAX_TRACKS: usize = 64;

/// Default maximum Ogg output size (16 MiB — 10 minutes of voice Opus at 128 kbps is
/// ~9.6 MB; typical 24–48 kbps is 1.8–3.6 MB).
pub const DEFAULT_MAX_OUTPUT: usize = 16 << 20;

// EBML / Matroska element IDs (with leading VINT marker bit preserved).
const ID_EBML: u32 = 0x1A45_DFA3;
const ID_DOC_TYPE: u32 = 0x4282;
const ID_VOID: u32 = 0xEC;
const ID_CRC32: u32 = 0xBF;
const ID_SEGMENT: u32 = 0x1853_8067;
const ID_SEEK_HEAD: u32 = 0x114D_9B74;
const ID_INFO: u32 = 0x1549_A966;
const ID_TRACKS: u32 = 0x1654_AE6B;
const ID_TRACK_ENTRY: u32 = 0xAE;
const ID_TRACK_NUMBER: u32 = 0xD7;
const ID_TRACK_TYPE: u32 = 0x83;
const ID_CODEC_ID: u32 = 0x86;
const ID_CODEC_PRIVATE: u32 = 0x63A2;
const ID_CODEC_DELAY: u32 = 0x56AA;
const ID_AUDIO: u32 = 0xE1;
const ID_SAMPLING_FREQ: u32 = 0xB5;
const ID_CHANNELS: u32 = 0x9F;
const ID_CLUSTER: u32 = 0x1F43_B675;
const ID_SIMPLE_BLOCK: u32 = 0xA3;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_DISCARD_PADDING: u32 = 0x75A2;
const ID_CUES: u32 = 0x1C53_BB6B;
const ID_TAGS: u32 = 0x1254_C367;
const ID_CHAPTERS: u32 = 0x1043_A770;
const ID_ATTACHMENTS: u32 = 0x1941_A469;

const TRACK_TYPE_AUDIO: u64 = 2;

/// Ogg page header flags (RFC 3533 §6).
const OGG_CONTINUED: u8 = 0x01;
const OGG_BOS: u8 = 0x02;
const OGG_EOS: u8 = 0x04;

/// A remuxed Ogg/Opus voice message and its exact playable duration at 48 kHz.
pub struct Remuxed {
    pub ogg: Vec<u8>,
    pub duration: Duration,
    pub channels: u8,
    pub pre_skip: u16,
    pub packets: usize,
}

/// Hand-written: audio bytes stay out of logs.
impl fmt::Debug for Remuxed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Remuxed")
            .field("ogg_len", &self.ogg.len())
            .field("duration_ms", &self.duration.as_millis())
            .field("channels", &self.channels)
            .field("pre_skip", &self.pre_skip)
            .field("packets", &self.packets)
            .finish()
    }
}

/// Why a WebM buffer could not be rewritten into Ogg/Opus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemuxError {
    /// Not a WebM/Matroska stream, truncated header/element, or invalid VINT/lacing.
    Malformed,
    /// No `A_OPUS` audio track was found (or `CodecPrivate` was not a valid `OpusHead`).
    NotOpus,
    /// An Opus packet had an invalid TOC or frame count.
    InvalidPacket,
    /// The stream contained no playable Opus audio past `pre_skip`.
    Empty,
    /// The remuxed output or packet count exceeded the configured cap.
    TooLarge,
}

/// Remuxes a WebM/Matroska Opus byte slice into an RFC 7845 Ogg/Opus stream using
/// [`DEFAULT_MAX_OUTPUT`].
#[cfg(test)]
pub fn remux(input: &[u8]) -> Result<Remuxed, RemuxError> {
    remux_bounded(input, DEFAULT_MAX_OUTPUT)
}

/// Remuxes a WebM/Matroska Opus byte slice into an RFC 7845 Ogg/Opus stream, refusing
/// output larger than `max_output` bytes. Rejects any truncated element or block.
pub fn remux_bounded(input: &[u8], max_output: usize) -> Result<Remuxed, RemuxError> {
    remux_inner(input, max_output, false)
}

/// Like [`remux_bounded`], but intended for the browser stop-failsafe salvage path where
/// the final `dataavailable` chunk may be missing and the last chunk can end inside a
/// `SimpleBlock`, `BlockGroup`, or trailing element of a streaming `Segment` / `Cluster`.
/// Stops at the last complete block on EOF truncation while still rejecting invalid EBML
/// ID/VINT syntax, non-Opus tracks, truncated headers, or invalid complete Opus packets.
/// Note: inside a streaming `Segment` / `Cluster`, a corrupt valid-VINT element size
/// pointing past `input.len()` is indistinguishable from EOF truncation and is salvaged
/// as a prefix of complete, validated Opus packets.
pub fn remux_salvage_bounded(input: &[u8], max_output: usize) -> Result<Remuxed, RemuxError> {
    remux_inner(input, max_output, true)
}

fn remux_inner(input: &[u8], max_output: usize, salvage: bool) -> Result<Remuxed, RemuxError> {
    let mut pos = 0usize;
    let mut saw_ebml = false;
    let mut saw_segment = false;
    let mut opus_track: Option<OpusTrack> = None;
    let mut packets: Vec<(&[u8], u64)> = Vec::new();
    let mut last_discard_ns: i64 = 0;

    while pos < input.len() {
        let (id, size, payload_start) = match read_element_header_checked(input, pos) {
            Ok(header) => header,
            Err(ReadErr::Truncated) if salvage && saw_segment && !packets.is_empty() => break,
            Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
        };
        match id {
            ID_EBML => {
                let end = known_end(payload_start, size, input.len())?;
                check_ebml_header(span(input, payload_start, end)?)?;
                saw_ebml = true;
                pos = end;
            }
            ID_SEGMENT => {
                if !saw_ebml {
                    return Err(RemuxError::Malformed);
                }
                saw_segment = true;
                let (seg_end, declared_seg_end, seg_salvage) = match size {
                    Some(len) => {
                        let len = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                        let end = payload_start
                            .checked_add(len)
                            .ok_or(RemuxError::Malformed)?;
                        if end <= input.len() {
                            (end, Some(end), false)
                        } else if salvage {
                            (input.len(), Some(end), true)
                        } else {
                            return Err(RemuxError::Malformed);
                        }
                    }
                    None => (input.len(), None, salvage),
                };
                pos = parse_segment(
                    input,
                    payload_start,
                    seg_end,
                    declared_seg_end,
                    seg_salvage,
                    &mut opus_track,
                    &mut packets,
                    &mut last_discard_ns,
                )?;
            }
            ID_VOID | ID_CRC32 => {
                pos = known_end(payload_start, size, input.len())?;
            }
            _ => {
                if !saw_ebml {
                    return Err(RemuxError::Malformed);
                }
                pos = known_end(payload_start, size, input.len())?;
            }
        }
    }

    if !saw_ebml || !saw_segment {
        return Err(RemuxError::Malformed);
    }
    let track = opus_track.ok_or(RemuxError::NotOpus)?;
    if packets.is_empty() {
        return Err(RemuxError::Empty);
    }

    let (opus_head, channels, pre_skip) = build_opus_head(&track)?;
    let discard_samples = if last_discard_ns > 0 {
        ns_to_opus_samples(last_discard_ns as u64)
    } else {
        0
    };

    let (ogg, final_granule) = write_ogg(&opus_head, &packets, discard_samples, max_output)?;
    let playable_samples = final_granule.saturating_sub(u64::from(pre_skip));
    if playable_samples == 0 {
        return Err(RemuxError::Empty);
    }
    let duration_ns = (u128::from(playable_samples) * 1_000_000_000) / u128::from(OPUS_CLOCK_HZ);
    let duration = Duration::from_nanos(u64::try_from(duration_ns).unwrap_or(u64::MAX));
    Ok(Remuxed {
        ogg,
        duration,
        channels,
        pre_skip,
        packets: packets.len(),
    })
}

struct OpusTrack<'a> {
    number: u64,
    codec_private: Option<&'a [u8]>,
    codec_delay_ns: u64,
    sampling_freq: Option<f64>,
    channels: Option<u64>,
}

fn check_ebml_header(header: &[u8]) -> Result<(), RemuxError> {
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

fn is_segment_boundary(id: u32) -> bool {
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

fn known_end_scoped(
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

#[expect(clippy::too_many_arguments)]
fn parse_segment<'a>(
    input: &'a [u8],
    mut pos: usize,
    seg_end: usize,
    declared_seg_end: Option<usize>,
    salvage: bool,
    opus_track: &mut Option<OpusTrack<'a>>,
    packets: &mut Vec<(&'a [u8], u64)>,
    last_discard_ns: &mut i64,
) -> Result<usize, RemuxError> {
    while pos < seg_end {
        let (id, size, start) = match read_element_header_checked(input, pos) {
            Ok(header) => header,
            Err(ReadErr::Truncated) if salvage && !packets.is_empty() => return Ok(seg_end),
            Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
        };
        if declared_seg_end.is_some_and(|declared| start > declared) {
            return Err(RemuxError::Malformed);
        }
        match id {
            ID_EBML | ID_SEGMENT => {
                // Unknown-size segment followed by a new top-level EBML/Segment.
                return Ok(pos);
            }
            ID_TRACKS => {
                let end = match size {
                    Some(_) => known_end(start, size, seg_end)?,
                    None => seg_end,
                };
                let (next, found) = parse_tracks(input, start, end, size.is_none())?;
                if opus_track.is_none() {
                    *opus_track = found;
                }
                pos = next;
            }
            ID_CLUSTER => {
                let track_num = opus_track.as_ref().ok_or(RemuxError::NotOpus)?.number;
                let (end, declared_cluster_end, unknown, cluster_salvage) = match size {
                    Some(len) => {
                        match known_end_scoped(start, Some(len), seg_end, declared_seg_end) {
                            Ok(end) => (end, Some(end), false, false),
                            Err(ReadErr::Truncated) if salvage => {
                                let declared =
                                    usize::try_from(len).ok().and_then(|l| start.checked_add(l));
                                (seg_end, declared, false, true)
                            }
                            Err(ReadErr::Truncated | ReadErr::Malformed) => {
                                return Err(RemuxError::Malformed);
                            }
                        }
                    }
                    None => (seg_end, declared_seg_end, true, salvage),
                };
                pos = parse_cluster(
                    input,
                    start,
                    end,
                    declared_cluster_end,
                    unknown,
                    cluster_salvage,
                    track_num,
                    packets,
                    last_discard_ns,
                )?;
            }
            ID_SEEK_HEAD | ID_INFO | ID_CUES | ID_TAGS | ID_CHAPTERS | ID_ATTACHMENTS | ID_VOID
            | ID_CRC32 => match known_end_scoped(start, size, seg_end, declared_seg_end) {
                Ok(end) => pos = end,
                Err(ReadErr::Truncated) if salvage && !packets.is_empty() => return Ok(seg_end),
                Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
            },
            _ => match known_end_scoped(start, size, seg_end, declared_seg_end) {
                Ok(end) => pos = end,
                Err(ReadErr::Truncated) if salvage && !packets.is_empty() => return Ok(seg_end),
                Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
            },
        }
    }
    Ok(pos)
}

fn parse_tracks<'a>(
    input: &'a [u8],
    mut pos: usize,
    limit: usize,
    unknown_size: bool,
) -> Result<(usize, Option<OpusTrack<'a>>), RemuxError> {
    let mut found = None;
    let mut count = 0usize;
    while pos < limit {
        let (id, size, start) = read_element_header(input, pos)?;
        if unknown_size && is_segment_boundary(id) {
            return Ok((pos, found));
        }
        let end = known_end(start, size, limit)?;
        if id == ID_TRACK_ENTRY {
            count += 1;
            if count > MAX_TRACKS {
                return Err(RemuxError::Malformed);
            }
            if found.is_none() {
                found = parse_track_entry(span(input, start, end)?)?;
            }
        }
        pos = end;
    }
    Ok((pos, found))
}

fn parse_track_entry(entry: &[u8]) -> Result<Option<OpusTrack<'_>>, RemuxError> {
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

#[expect(clippy::too_many_arguments)]
fn parse_cluster<'a>(
    input: &'a [u8],
    mut pos: usize,
    limit: usize,
    declared_limit: Option<usize>,
    unknown_size: bool,
    salvage_tail: bool,
    track_num: u64,
    packets: &mut Vec<(&'a [u8], u64)>,
    last_discard_ns: &mut i64,
) -> Result<usize, RemuxError> {
    while pos < limit {
        let (id, size, start) = match read_element_header_checked(input, pos) {
            Ok(header) => header,
            Err(ReadErr::Truncated) if salvage_tail => return Ok(limit),
            Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
        };
        if declared_limit.is_some_and(|declared| start > declared) {
            return Err(RemuxError::Malformed);
        }
        if unknown_size && is_segment_boundary(id) {
            return Ok(pos);
        }
        let end = match known_end_scoped(start, size, limit, declared_limit) {
            Ok(end) => end,
            Err(ReadErr::Truncated) if salvage_tail => return Ok(limit),
            Err(ReadErr::Truncated | ReadErr::Malformed) => return Err(RemuxError::Malformed),
        };
        match id {
            ID_SIMPLE_BLOCK => {
                if extract_block(span(input, start, end)?, track_num, packets)? {
                    *last_discard_ns = 0;
                }
            }
            ID_BLOCK_GROUP => {
                let mut gpos = start;
                let mut block: Option<&'a [u8]> = None;
                let mut discard: i64 = 0;
                while gpos < end {
                    let (gid, gsize, gstart) = read_element_header(input, gpos)?;
                    let gend = known_end(gstart, gsize, end)?;
                    match gid {
                        ID_BLOCK => block = Some(span(input, gstart, gend)?),
                        ID_DISCARD_PADDING => discard = read_sint(span(input, gstart, gend)?)?,
                        _ => {}
                    }
                    gpos = gend;
                }
                if let Some(block) = block
                    && extract_block(block, track_num, packets)?
                {
                    *last_discard_ns = discard;
                }
            }
            _ => {}
        }
        pos = end;
    }
    Ok(pos)
}

/// Parses a Matroska `SimpleBlock` or `Block`, appending each Opus frame belonging to
/// `track_num` to `packets`. Returns `true` if at least one packet matched `track_num`.
fn extract_block<'a>(
    block: &'a [u8],
    track_num: u64,
    packets: &mut Vec<(&'a [u8], u64)>,
) -> Result<bool, RemuxError> {
    extract_block_with(block, track_num, |frame, samples| {
        if packets.len() >= MAX_PACKETS {
            return Err(RemuxError::TooLarge);
        }
        packets.push((frame, samples));
        Ok(())
    })
}

/// Parses a Matroska `SimpleBlock` or `Block`, calling `on_frame(frame, samples)` for
/// each Opus packet belonging to `track_num`. Returns `true` if at least one packet
/// matched `track_num`.
fn extract_block_with<'a>(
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

/// Validates or synthesizes an RFC 7845 §5.1 `OpusHead` identification packet.
fn build_opus_head(track: &OpusTrack<'_>) -> Result<(Vec<u8>, u8, u16), RemuxError> {
    let delay_samples = ns_to_opus_samples(track.codec_delay_ns);
    let fallback_rate = track
        .sampling_freq
        .filter(|r| r.is_finite() && *r >= 1.0 && *r <= f64::from(u32::MAX))
        .map_or(OPUS_CLOCK_HZ as u32, |r| r.round() as u32);

    if let Some(raw) = track.codec_private {
        // The 19 bytes every `OpusHead` has (read at fixed places), then the channel
        // mapping table of a family other than 0.
        let Some((fixed, mapping)) = raw
            .split_first_chunk::<19>()
            .filter(|(fixed, _)| fixed.starts_with(b"OpusHead"))
        else {
            return Err(RemuxError::NotOpus);
        };
        let mut fixed = *fixed;
        // RFC 7845 §5.1: major version (high nibble) must be 0.
        if fixed[8] & 0xF0 != 0 {
            return Err(RemuxError::NotOpus);
        }
        let channels = fixed[9];
        if channels == 0 {
            return Err(RemuxError::NotOpus);
        }
        let mapping_family = fixed[18];
        if mapping_family == 0 {
            if !mapping.is_empty() {
                return Err(RemuxError::NotOpus);
            }
        } else {
            // Stream count, coupled count, then one byte per channel.
            let expected = 2usize
                .checked_add(usize::from(channels))
                .ok_or(RemuxError::NotOpus)?;
            if mapping.len() != expected {
                return Err(RemuxError::NotOpus);
            }
            let &[stream_count, coupled_count, ..] = mapping else {
                return Err(RemuxError::NotOpus);
            };
            if stream_count == 0 || coupled_count > stream_count {
                return Err(RemuxError::NotOpus);
            }
        }
        fixed[8] = 1;
        let mut pre_skip = u16::from_le_bytes([fixed[10], fixed[11]]);
        if pre_skip == 0 && delay_samples > 0 {
            pre_skip = u16::try_from(delay_samples).unwrap_or(u16::MAX);
            [fixed[10], fixed[11]] = pre_skip.to_le_bytes();
        }
        let rate = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]);
        if rate == 0 {
            [fixed[12], fixed[13], fixed[14], fixed[15]] = fallback_rate.to_le_bytes();
        }
        let mut head = fixed.to_vec();
        head.extend_from_slice(mapping);
        return Ok((head, channels, pre_skip));
    }

    // Minimal muxer omitted CodecPrivate: synthesize a mapping-family-0 OpusHead.
    let channels_u64 = track.channels.unwrap_or(1);
    if !(1..=2).contains(&channels_u64) {
        return Err(RemuxError::NotOpus);
    }
    let channels = channels_u64 as u8;
    let pre_skip = u16::try_from(delay_samples).unwrap_or(u16::MAX);
    let mut head = Vec::with_capacity(19);
    head.extend_from_slice(b"OpusHead");
    head.push(1); // version
    head.push(channels);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&fallback_rate.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family
    Ok((head, channels, pre_skip))
}

/// Minimal RFC 7845 §5.2 `OpusTags` packet: fixed vendor string, zero user comments.
fn build_opus_tags() -> Vec<u8> {
    const VENDOR: &[u8] = b"matrix-rat";
    let mut tags = Vec::with_capacity(8 + 4 + VENDOR.len() + 4);
    tags.extend_from_slice(b"OpusTags");
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR);
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

/// Returns the decoded duration (in 48 kHz samples) of one Opus packet from its RFC 6716
/// TOC byte (and frame-count byte for code 3).
pub fn opus_packet_samples(packet: &[u8]) -> Result<u64, RemuxError> {
    let &toc = packet.first().ok_or(RemuxError::InvalidPacket)?;
    let config = toc >> 3;
    let frame_samples: u64 = match config {
        // SILK-only NB (0..=3), MB (4..=7), WB (8..=11): 10, 20, 40, 60 ms.
        0..=11 => match config & 0x03 {
            0 => 480,
            1 => 960,
            2 => 1920,
            _ => 2880,
        },
        // Hybrid SWB (12..=13), FB (14..=15): 10, 20 ms.
        12..=15 => match config & 0x01 {
            0 => 480,
            _ => 960,
        },
        // CELT-only NB (16..=19), WB (20..=23), SWB (24..=27), FB (28..=31): 2.5, 5, 10, 20 ms.
        16..=31 => match config & 0x03 {
            0 => 120,
            1 => 240,
            2 => 480,
            _ => 960,
        },
        _ => unreachable!("5-bit config"),
    };
    let frames: u64 = match toc & 0x03 {
        0 => 1,
        1 | 2 => 2,
        3 => {
            let &count_byte = packet.get(1).ok_or(RemuxError::InvalidPacket)?;
            let count = u64::from(count_byte & 0x3F);
            if !(1..=48).contains(&count) {
                return Err(RemuxError::InvalidPacket);
            }
            count
        }
        _ => unreachable!("2-bit code"),
    };
    let total = frames.saturating_mul(frame_samples);
    // RFC 6716 §3.2.5: a single Opus packet never exceeds 120 ms (5760 samples at 48 kHz).
    if total == 0 || total > 5760 {
        return Err(RemuxError::InvalidPacket);
    }
    Ok(total)
}

fn ns_to_opus_samples(ns: u64) -> u64 {
    let scaled = (u128::from(ns) * u128::from(OPUS_CLOCK_HZ) + 500_000_000) / 1_000_000_000;
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

fn write_ogg(
    opus_head: &[u8],
    packets: &[(&[u8], u64)],
    discard_samples: u64,
    max_output: usize,
) -> Result<(Vec<u8>, u64), RemuxError> {
    let payload_sum: usize = packets
        .iter()
        .try_fold(0usize, |acc, (p, _)| acc.checked_add(p.len()))
        .ok_or(RemuxError::TooLarge)?;
    if payload_sum > max_output {
        return Err(RemuxError::TooLarge);
    }

    let mut writer = OggWriter::new(BITSTREAM_SERIAL, max_output, payload_sum.min(max_output));
    // Page 0: BOS with OpusHead only (RFC 7845 §3).
    writer.write_single_packet(opus_head, OGG_BOS, 0)?;
    // Page 1: OpusTags only (RFC 7845 §3).
    let tags = build_opus_tags();
    writer.write_single_packet(&tags, 0, 0)?;

    let mut page_segments: Vec<u8> = Vec::with_capacity(255);
    let mut page_body: Vec<u8> = Vec::with_capacity(4096);
    let mut page_samples: u64 = 0;
    let mut page_granule: u64 = 0;
    let mut total_samples: u64 = 0;

    let last_idx = packets.len() - 1;
    for (idx, &(packet, samples)) in packets.iter().enumerate() {
        let is_last = idx == last_idx;
        total_samples = total_samples
            .checked_add(samples)
            .ok_or(RemuxError::TooLarge)?;
        let packet_granule = if is_last {
            // RFC 7845 §4.4: trim at most `samples - 1` from the final packet so the EOS
            // page's granule always stays strictly after any earlier completed packet.
            let trim = discard_samples.min(samples.saturating_sub(1));
            total_samples - trim
        } else {
            total_samples
        };

        let segs_needed = packet.len() / 255 + 1;
        // Flush current page before a packet that would push us past 255 lacing entries
        // (or once we already accumulated ~1 s of audio).
        if !page_segments.is_empty()
            && (page_segments.len() + segs_needed > 255 || page_samples >= PAGE_TARGET_SAMPLES)
        {
            writer.write_page(0, page_granule, &page_segments, &page_body)?;
            page_segments.clear();
            page_body.clear();
            page_samples = 0;
        }

        if segs_needed <= 255 {
            push_packet_lacing(&mut page_segments, packet.len());
            page_body.extend_from_slice(packet);
            page_samples = page_samples.saturating_add(samples);
            page_granule = packet_granule;
        } else {
            // Very large Opus packet (> 65,024 bytes): span across continuation pages.
            let mut continued = 0u8;
            // Pages of 255 full segments, then what is left.
            let (full, tail) = packet.as_chunks::<{ 255 * 255 }>();
            for chunk in full {
                writer.write_page(continued, u64::MAX, &[255u8; 255], chunk)?;
                continued = OGG_CONTINUED;
            }
            push_packet_lacing(&mut page_segments, tail.len());
            page_body.extend_from_slice(tail);
            let flags = continued | if is_last { OGG_EOS } else { 0 };
            writer.write_page(flags, packet_granule, &page_segments, &page_body)?;
            page_segments.clear();
            page_body.clear();
            page_samples = 0;
            page_granule = packet_granule;
            continue;
        }

        if is_last {
            writer.write_page(OGG_EOS, packet_granule, &page_segments, &page_body)?;
            page_segments.clear();
            page_body.clear();
        }
    }

    Ok((writer.out, page_granule))
}

fn push_packet_lacing(segments: &mut Vec<u8>, len: usize) {
    let full = len / 255;
    let rem = (len % 255) as u8;
    segments.extend(std::iter::repeat_n(255u8, full));
    segments.push(rem);
}

struct OggWriter {
    serial: u32,
    seq: u32,
    max_output: usize,
    out: Vec<u8>,
}

impl OggWriter {
    fn new(serial: u32, max_output: usize, hint: usize) -> Self {
        let mut out = Vec::new();
        let _ = out.try_reserve(hint.saturating_add(512).min(max_output));
        Self {
            serial,
            seq: 0,
            max_output,
            out,
        }
    }

    fn write_single_packet(
        &mut self,
        packet: &[u8],
        flags: u8,
        granule: u64,
    ) -> Result<(), RemuxError> {
        let mut segments = Vec::with_capacity(packet.len() / 255 + 1);
        push_packet_lacing(&mut segments, packet.len());
        if segments.len() > 255 {
            return Err(RemuxError::Malformed);
        }
        self.write_page(flags, granule, &segments, packet)
    }

    fn write_page(
        &mut self,
        flags: u8,
        granule: u64,
        segments: &[u8],
        body: &[u8],
    ) -> Result<(), RemuxError> {
        debug_assert!(segments.len() <= 255);
        let page_len = 27usize
            .checked_add(segments.len())
            .and_then(|n| n.checked_add(body.len()))
            .ok_or(RemuxError::TooLarge)?;
        let new_len = self
            .out
            .len()
            .checked_add(page_len)
            .ok_or(RemuxError::TooLarge)?;
        if new_len > self.max_output {
            return Err(RemuxError::TooLarge);
        }
        if self.out.try_reserve(page_len).is_err() {
            return Err(RemuxError::TooLarge);
        }
        let start = self.out.len();
        self.out.extend_from_slice(b"OggS");
        self.out.push(0); // structure version
        self.out.push(flags);
        self.out.extend_from_slice(&granule.to_le_bytes());
        self.out.extend_from_slice(&self.serial.to_le_bytes());
        self.out.extend_from_slice(&self.seq.to_le_bytes());
        self.out.extend_from_slice(&0u32.to_le_bytes()); // CRC placeholder
        self.out.push(segments.len() as u8);
        self.out.extend_from_slice(segments);
        self.out.extend_from_slice(body);
        // The page was written just above: its header alone is 27 bytes.
        let crc = ogg_crc32(self.out.get(start..).unwrap_or_default());
        if let Some(field) = self.out.get_mut(start + 22..start + 26) {
            field.copy_from_slice(&crc.to_le_bytes());
        }
        self.seq = self.seq.wrapping_add(1);
        Ok(())
    }
}

/// Unreflected (MSB-first) Ogg CRC-32 table for generator polynomial `0x04C11DB7`
/// (RFC 3533 §6).
#[expect(
    clippy::indexing_slicing,
    reason = "worked out while building: `i` runs over the 256 entries, and an index out \
              of range would stop the build, not the app"
)]
const OGG_CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut r = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if r & 0x8000_0000 != 0 {
                r = (r << 1) ^ 0x04C1_1DB7;
            } else {
                r <<= 1;
            }
            bit += 1;
        }
        table[i] = r;
        i += 1;
    }
    table
};

#[expect(
    clippy::indexing_slicing,
    reason = "a byte's 256 values index the table's 256 entries"
)]
fn ogg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        let idx = ((crc >> 24) as u8 ^ b) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[idx];
    }
    crc
}

// --- EBML primitive readers -------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadErr {
    /// Ran out of input bytes mid-header or mid-element (EOF truncation).
    Truncated,
    /// Invalid EBML ID/VINT syntax or overflow (never ignored, even when salvaging).
    Malformed,
}

fn read_element_header(input: &[u8], pos: usize) -> Result<(u32, Option<u64>, usize), RemuxError> {
    read_element_header_checked(input, pos).map_err(|err| match err {
        ReadErr::Truncated | ReadErr::Malformed => RemuxError::Malformed,
    })
}

fn read_element_header_checked(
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
fn span(data: &[u8], start: usize, end: usize) -> Result<&[u8], RemuxError> {
    data.get(start..end).ok_or(RemuxError::Malformed)
}

/// `data[at..]`, or `Malformed` (as [`span`]).
fn tail(data: &[u8], at: usize) -> Result<&[u8], RemuxError> {
    data.get(at..).ok_or(RemuxError::Malformed)
}

fn known_end(start: usize, size: Option<u64>, limit: usize) -> Result<usize, RemuxError> {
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

fn read_sint(data: &[u8]) -> Result<i64, RemuxError> {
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

// --- Incremental / streaming WebM/Opus -> Ogg/Opus remuxer (A1-6) -----------------------

/// Incremental Ogg/Opus page emitter that holds only one pending trailing packet (so the
/// final packet receives `OGG_EOS` and `DiscardPadding`) and flushes completed ~1 s Ogg
/// pages straight into `OggWriter::out`.
struct OggStreamWriter {
    writer: OggWriter,
    page_segments: Vec<u8>,
    page_body: Vec<u8>,
    page_samples: u64,
    page_granule: u64,
    total_samples: u64,
    packets_seen: usize,
    pending_packet: Vec<u8>,
    pending_samples: Option<u64>,
    last_discard_ns: i64,
}

impl OggStreamWriter {
    fn new(opus_head: &[u8], max_output: usize, size_hint: usize) -> Result<Self, RemuxError> {
        // Reserve once slightly above the WebM hint (clamped to `max_output`) so the
        // growing Ogg buffer avoids doubling reallocations in wasm linear memory.
        let hint = size_hint
            .saturating_add(size_hint / 32)
            .saturating_add(4096)
            .min(max_output);
        let mut writer = OggWriter::new(BITSTREAM_SERIAL, max_output, hint);
        writer.write_single_packet(opus_head, OGG_BOS, 0)?;
        let tags = build_opus_tags();
        writer.write_single_packet(&tags, 0, 0)?;
        Ok(Self {
            writer,
            page_segments: Vec::with_capacity(255),
            page_body: Vec::with_capacity(4096),
            page_samples: 0,
            page_granule: 0,
            total_samples: 0,
            packets_seen: 0,
            pending_packet: Vec::new(),
            pending_samples: None,
            last_discard_ns: 0,
        })
    }

    fn push_packet(&mut self, frame: &[u8], samples: u64) -> Result<(), RemuxError> {
        if self.packets_seen >= MAX_PACKETS {
            return Err(RemuxError::TooLarge);
        }
        self.packets_seen += 1;
        if let Some(prev_samples) = self.pending_samples.take() {
            let prev = std::mem::take(&mut self.pending_packet);
            let res = self.emit_packet(&prev, prev_samples, false);
            self.pending_packet = prev;
            res?;
        }
        self.pending_packet.clear();
        self.pending_packet.extend_from_slice(frame);
        self.pending_samples = Some(samples);
        Ok(())
    }

    fn emit_packet(
        &mut self,
        packet: &[u8],
        samples: u64,
        is_last: bool,
    ) -> Result<(), RemuxError> {
        self.total_samples = self
            .total_samples
            .checked_add(samples)
            .ok_or(RemuxError::TooLarge)?;
        let packet_granule = if is_last {
            let discard_samples = if self.last_discard_ns > 0 {
                ns_to_opus_samples(self.last_discard_ns as u64)
            } else {
                0
            };
            let trim = discard_samples.min(samples.saturating_sub(1));
            self.total_samples - trim
        } else {
            self.total_samples
        };

        let segs_needed = packet.len() / 255 + 1;
        if !self.page_segments.is_empty()
            && (self.page_segments.len() + segs_needed > 255
                || self.page_samples >= PAGE_TARGET_SAMPLES)
        {
            self.writer
                .write_page(0, self.page_granule, &self.page_segments, &self.page_body)?;
            self.page_segments.clear();
            self.page_body.clear();
            self.page_samples = 0;
        }

        if segs_needed <= 255 {
            push_packet_lacing(&mut self.page_segments, packet.len());
            self.page_body.extend_from_slice(packet);
            self.page_samples = self.page_samples.saturating_add(samples);
            self.page_granule = packet_granule;
            if is_last {
                self.writer.write_page(
                    OGG_EOS,
                    packet_granule,
                    &self.page_segments,
                    &self.page_body,
                )?;
                self.page_segments.clear();
                self.page_body.clear();
            }
        } else {
            let mut continued = 0u8;
            let (full, tail) = packet.as_chunks::<{ 255 * 255 }>();
            for chunk in full {
                self.writer
                    .write_page(continued, u64::MAX, &[255u8; 255], chunk)?;
                continued = OGG_CONTINUED;
            }
            push_packet_lacing(&mut self.page_segments, tail.len());
            self.page_body.extend_from_slice(tail);
            let flags = continued | if is_last { OGG_EOS } else { 0 };
            self.writer
                .write_page(flags, packet_granule, &self.page_segments, &self.page_body)?;
            self.page_segments.clear();
            self.page_body.clear();
            self.page_samples = 0;
            self.page_granule = packet_granule;
        }
        Ok(())
    }

    fn finish(mut self) -> Result<(Vec<u8>, u64, usize), RemuxError> {
        let Some(last_samples) = self.pending_samples.take() else {
            return Err(RemuxError::Empty);
        };
        let last_packet = std::mem::take(&mut self.pending_packet);
        self.emit_packet(&last_packet, last_samples, true)?;
        Ok((self.writer.out, self.page_granule, self.packets_seen))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SkipReturn {
    TopLevel,
    Segment {
        remaining: Option<u64>,
    },
    Tracks {
        segment_remaining: Option<u64>,
        tracks_remaining: Option<u64>,
    },
    Cluster {
        segment_remaining: Option<u64>,
        cluster_remaining: Option<u64>,
    },
}

impl SkipReturn {
    fn into_state(self) -> StreamState {
        match self {
            Self::TopLevel => StreamState::TopLevel,
            Self::Segment { remaining } => StreamState::Segment { remaining },
            Self::Tracks {
                segment_remaining,
                tracks_remaining,
            } => StreamState::Tracks {
                segment_remaining,
                tracks_remaining,
            },
            Self::Cluster {
                segment_remaining,
                cluster_remaining,
            } => StreamState::Cluster {
                segment_remaining,
                cluster_remaining,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamState {
    TopLevel,
    Segment {
        remaining: Option<u64>,
    },
    Tracks {
        segment_remaining: Option<u64>,
        tracks_remaining: Option<u64>,
    },
    Cluster {
        segment_remaining: Option<u64>,
        cluster_remaining: Option<u64>,
    },
    Skipping {
        skip_remaining: u64,
        return_state: SkipReturn,
    },
}

/// Reads an EBML header from `buf[pos..]` bounded by an optional enclosing container's
/// `remaining` byte count. Returns `Ok(None)` when more bytes may still arrive, or
/// `Err(RemuxError::Malformed)` when the container has already ended mid-header or the
/// EBML ID/VINT syntax is invalid.
fn read_scoped_header(
    buf: &[u8],
    pos: usize,
    remaining: Option<u64>,
) -> Result<Option<(u32, Option<u64>, usize)>, RemuxError> {
    let avail = buf.len().saturating_sub(pos);
    if avail == 0 {
        return Ok(None);
    }
    let (scope_len, container_complete) = match remaining {
        Some(rem) => {
            let rem_usize = usize::try_from(rem).unwrap_or(usize::MAX);
            if avail >= rem_usize {
                (rem_usize, true)
            } else {
                (avail, false)
            }
        }
        None => (avail, false),
    };
    let slice = span(buf, pos, pos.saturating_add(scope_len))?;
    match read_element_header_checked(slice, 0) {
        Ok((id, size, rel_start)) => Ok(Some((id, size, pos + rel_start))),
        Err(ReadErr::Truncated) if !container_complete => Ok(None),
        Err(ReadErr::Truncated | ReadErr::Malformed) => Err(RemuxError::Malformed),
    }
}

/// Streaming WebM/Matroska Opus -> Ogg/Opus remuxer (`A1-6`).
///
/// Accepts incremental `MediaRecorder` chunks via [`Self::push`], emitting completed Ogg
/// pages immediately into the output buffer and discarding consumed WebM bytes after each
/// chunk so wasm linear memory holds only the growing Ogg output plus one tiny rolling
/// scratch window (never a full-recording WebM copy alongside the Ogg output).
pub struct WebmOpusStream {
    max_input: usize,
    max_output: usize,
    size_hint: usize,
    total_in: usize,
    buf: Vec<u8>,
    peak_buf: usize,
    max_element: usize,
    state: StreamState,
    saw_ebml: bool,
    saw_segment: bool,
    tracks_count: usize,
    track_num: Option<u64>,
    channels: u8,
    pre_skip: u16,
    ogg: Option<OggStreamWriter>,
}

/// Hand-written: audio bytes stay out of logs.
impl fmt::Debug for WebmOpusStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebmOpusStream")
            .field("total_in", &self.total_in)
            .field("buf_len", &self.buf.len())
            .field("peak_buf", &self.peak_buf)
            .field("saw_ebml", &self.saw_ebml)
            .field("saw_segment", &self.saw_segment)
            .finish_non_exhaustive()
    }
}

impl WebmOpusStream {
    /// Starts a new streaming remuxer bounded by `max_input` raw WebM bytes and
    /// `max_output` Ogg bytes, pre-reserving the output buffer using `size_hint`.
    pub fn new(max_input: usize, max_output: usize, size_hint: usize) -> Self {
        Self {
            max_input,
            max_output,
            size_hint,
            total_in: 0,
            buf: Vec::new(),
            peak_buf: 0,
            max_element: 0,
            state: StreamState::TopLevel,
            saw_ebml: false,
            saw_segment: false,
            tracks_count: 0,
            track_num: None,
            channels: 0,
            pre_skip: 0,
            ogg: None,
        }
    }

    /// Feeds one WebM chunk, parsing every completed block into Ogg pages and dropping
    /// consumed input bytes immediately.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), RemuxError> {
        if chunk.is_empty() {
            return Ok(());
        }
        let next_total = self
            .total_in
            .checked_add(chunk.len())
            .ok_or(RemuxError::TooLarge)?;
        if next_total > self.max_input {
            return Err(RemuxError::TooLarge);
        }
        self.total_in = next_total;
        self.buf.extend_from_slice(chunk);
        self.peak_buf = self.peak_buf.max(self.buf.len());
        self.drain()
    }

    /// Peak rolling WebM scratch buffer size reached so far (for diagnostics, fuzzing, and tests).
    pub fn peak_buf_bytes(&self) -> usize {
        self.peak_buf
    }

    /// Largest single atomic element (`EBML`, `TrackEntry`, `SimpleBlock`, or `BlockGroup`)
    /// buffered by the stream so far (for non-tautological streaming memory assertions).
    pub fn max_element_bytes(&self) -> usize {
        self.max_element
    }

    /// Finishes the stream, writing the Ogg EOS page and returning the remuxed recording.
    ///
    /// When `salvage` is `true` (browser stop-failsafe path), EOF truncation after valid
    /// headers and at least one complete Opus packet stops at the last complete block;
    /// invalid EBML syntax, truncated headers, and strict-mode truncation still fail.
    pub fn finish(mut self, salvage: bool) -> Result<Remuxed, RemuxError> {
        self.drain()?;
        if !self.saw_ebml || !self.saw_segment {
            return Err(RemuxError::Malformed);
        }
        let clean_eof = self.buf.is_empty()
            && matches!(
                self.state,
                StreamState::TopLevel
                    | StreamState::Segment {
                        remaining: None | Some(0)
                    }
                    | StreamState::Tracks {
                        segment_remaining: None | Some(0),
                        tracks_remaining: None | Some(0),
                    }
                    | StreamState::Cluster {
                        segment_remaining: None | Some(0),
                        cluster_remaining: None | Some(0),
                    }
            );
        if !clean_eof && (!salvage || !self.can_salvage_eof()) {
            return Err(RemuxError::Malformed);
        }
        let ogg = self.ogg.ok_or(RemuxError::NotOpus)?;
        let (ogg_bytes, final_granule, packets) = ogg.finish()?;
        let playable_samples = final_granule.saturating_sub(u64::from(self.pre_skip));
        if playable_samples == 0 {
            return Err(RemuxError::Empty);
        }
        let duration_ns =
            (u128::from(playable_samples) * 1_000_000_000) / u128::from(OPUS_CLOCK_HZ);
        let duration = Duration::from_nanos(u64::try_from(duration_ns).unwrap_or(u64::MAX));
        Ok(Remuxed {
            ogg: ogg_bytes,
            duration,
            channels: self.channels,
            pre_skip: self.pre_skip,
            packets,
        })
    }

    fn can_salvage_eof(&self) -> bool {
        let has_packets = self.ogg.as_ref().is_some_and(|o| o.packets_seen > 0);
        if !has_packets {
            return false;
        }
        match self.state {
            StreamState::TopLevel => {
                // Only salvage a truncated top-level header (never a truncated EBML body).
                self.buf.is_empty()
                    || matches!(
                        read_element_header_checked(&self.buf, 0),
                        Err(ReadErr::Truncated)
                    )
            }
            StreamState::Segment { .. } | StreamState::Cluster { .. } => true,
            StreamState::Skipping { return_state, .. } => match return_state {
                SkipReturn::Segment { .. } | SkipReturn::Cluster { .. } => true,
                SkipReturn::TopLevel | SkipReturn::Tracks { .. } => false,
            },
            // A list of tracks without a length is whole where one of its entries ends, one
            // with a length only at its own end (the state is `Segment` by then).
            StreamState::Tracks {
                tracks_remaining, ..
            } => tracks_remaining.is_none() && self.buf.is_empty(),
        }
    }

    fn drain(&mut self) -> Result<(), RemuxError> {
        let mut pos = 0usize;
        let result = self.drain_at(&mut pos);
        if pos > 0 {
            self.buf.drain(..pos);
        }
        result
    }

    fn drain_at(&mut self, pos: &mut usize) -> Result<(), RemuxError> {
        loop {
            match self.state {
                StreamState::Skipping {
                    skip_remaining,
                    return_state,
                } => {
                    let avail = self.buf.len().saturating_sub(*pos);
                    if avail == 0 {
                        return Ok(());
                    }
                    let take = avail.min(usize::try_from(skip_remaining).unwrap_or(usize::MAX));
                    *pos += take;
                    let left = skip_remaining - (take as u64);
                    if left == 0 {
                        self.state = return_state.into_state();
                    } else {
                        self.state = StreamState::Skipping {
                            skip_remaining: left,
                            return_state,
                        };
                        return Ok(());
                    }
                }
                StreamState::TopLevel => {
                    let Some((id, size, payload_start)) =
                        read_scoped_header(&self.buf, *pos, None)?
                    else {
                        return Ok(());
                    };
                    match id {
                        ID_EBML => {
                            let len = size
                                .and_then(|n| usize::try_from(n).ok())
                                .ok_or(RemuxError::Malformed)?;
                            let end = payload_start
                                .checked_add(len)
                                .ok_or(RemuxError::Malformed)?;
                            if end > self.buf.len() {
                                return Ok(());
                            }
                            self.max_element = self.max_element.max(end - *pos);
                            check_ebml_header(span(&self.buf, payload_start, end)?)?;
                            self.saw_ebml = true;
                            *pos = end;
                        }
                        ID_SEGMENT => {
                            if !self.saw_ebml {
                                return Err(RemuxError::Malformed);
                            }
                            if let Some(len) = size {
                                let _ = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                            }
                            self.saw_segment = true;
                            *pos = payload_start;
                            self.state = StreamState::Segment { remaining: size };
                        }
                        ID_VOID | ID_CRC32 => {
                            let len = size.ok_or(RemuxError::Malformed)?;
                            let _ = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                            *pos = payload_start;
                            if len > 0 {
                                self.state = StreamState::Skipping {
                                    skip_remaining: len,
                                    return_state: SkipReturn::TopLevel,
                                };
                            }
                        }
                        _ => {
                            if !self.saw_ebml {
                                return Err(RemuxError::Malformed);
                            }
                            let len = size.ok_or(RemuxError::Malformed)?;
                            let _ = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                            *pos = payload_start;
                            if len > 0 {
                                self.state = StreamState::Skipping {
                                    skip_remaining: len,
                                    return_state: SkipReturn::TopLevel,
                                };
                            }
                        }
                    }
                }
                StreamState::Segment { remaining } => {
                    if remaining == Some(0) {
                        self.state = StreamState::TopLevel;
                        continue;
                    }
                    let Some((id, size, payload_start)) =
                        read_scoped_header(&self.buf, *pos, remaining)?
                    else {
                        return Ok(());
                    };
                    let header_len = (payload_start - *pos) as u64;
                    match id {
                        ID_EBML | ID_SEGMENT => {
                            self.state = StreamState::TopLevel;
                        }
                        ID_TRACKS => {
                            let (after_tracks, tracks_rem) = match size {
                                Some(len) => {
                                    let _ =
                                        usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                                    let total =
                                        header_len.checked_add(len).ok_or(RemuxError::Malformed)?;
                                    if remaining.is_some_and(|r| total > r) {
                                        return Err(RemuxError::Malformed);
                                    }
                                    (remaining.map(|r| r - total), Some(len))
                                }
                                None => (remaining.map(|r| r - header_len), None),
                            };
                            self.tracks_count = 0;
                            *pos = payload_start;
                            self.state = StreamState::Tracks {
                                segment_remaining: after_tracks,
                                tracks_remaining: tracks_rem,
                            };
                        }
                        ID_CLUSTER => {
                            if self.track_num.is_none() {
                                return Err(RemuxError::NotOpus);
                            }
                            let (after_cluster, cluster_rem) = match size {
                                Some(len) => {
                                    let _ =
                                        usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                                    let total =
                                        header_len.checked_add(len).ok_or(RemuxError::Malformed)?;
                                    if remaining.is_some_and(|r| total > r) {
                                        return Err(RemuxError::Malformed);
                                    }
                                    (remaining.map(|r| r - total), Some(len))
                                }
                                None => (remaining.map(|r| r - header_len), None),
                            };
                            *pos = payload_start;
                            self.state = StreamState::Cluster {
                                segment_remaining: after_cluster,
                                cluster_remaining: cluster_rem,
                            };
                        }
                        _ => {
                            let len = size.ok_or(RemuxError::Malformed)?;
                            let _ = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                            let total = header_len.checked_add(len).ok_or(RemuxError::Malformed)?;
                            if remaining.is_some_and(|r| total > r) {
                                return Err(RemuxError::Malformed);
                            }
                            let next_seg = remaining.map(|r| r - total);
                            *pos = payload_start;
                            if len > 0 {
                                self.state = StreamState::Skipping {
                                    skip_remaining: len,
                                    return_state: SkipReturn::Segment {
                                        remaining: next_seg,
                                    },
                                };
                            } else {
                                self.state = StreamState::Segment {
                                    remaining: next_seg,
                                };
                            }
                        }
                    }
                }
                StreamState::Tracks {
                    segment_remaining,
                    tracks_remaining,
                } => {
                    if tracks_remaining == Some(0)
                        || (tracks_remaining.is_none() && segment_remaining == Some(0))
                    {
                        self.state = StreamState::Segment {
                            remaining: segment_remaining,
                        };
                        continue;
                    }
                    let active_rem = tracks_remaining.or(segment_remaining);
                    let Some((id, size, payload_start)) =
                        read_scoped_header(&self.buf, *pos, active_rem)?
                    else {
                        return Ok(());
                    };
                    if tracks_remaining.is_none() && is_segment_boundary(id) {
                        self.state = StreamState::Segment {
                            remaining: segment_remaining,
                        };
                        continue;
                    }
                    let header_len = (payload_start - *pos) as u64;
                    let len = size.ok_or(RemuxError::Malformed)?;
                    let len_usize = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                    let total = header_len.checked_add(len).ok_or(RemuxError::Malformed)?;
                    if active_rem.is_some_and(|r| total > r) {
                        return Err(RemuxError::Malformed);
                    }
                    let (next_seg, next_tracks) = if tracks_remaining.is_some() {
                        (segment_remaining, tracks_remaining.map(|r| r - total))
                    } else {
                        (segment_remaining.map(|r| r - total), None)
                    };
                    if id == ID_TRACK_ENTRY {
                        if self.track_num.is_none() {
                            let end = payload_start
                                .checked_add(len_usize)
                                .ok_or(RemuxError::Malformed)?;
                            if end > self.buf.len() {
                                return Ok(());
                            }
                            self.max_element = self.max_element.max(end - *pos);
                            self.tracks_count += 1;
                            if self.tracks_count > MAX_TRACKS {
                                return Err(RemuxError::Malformed);
                            }
                            if let Some(track) =
                                parse_track_entry(span(&self.buf, payload_start, end)?)?
                            {
                                let (opus_head, channels, pre_skip) = build_opus_head(&track)?;
                                let writer = OggStreamWriter::new(
                                    &opus_head,
                                    self.max_output,
                                    self.size_hint,
                                )?;
                                self.track_num = Some(track.number);
                                self.channels = channels;
                                self.pre_skip = pre_skip;
                                self.ogg = Some(writer);
                            }
                            *pos = end;
                            self.state = StreamState::Tracks {
                                segment_remaining: next_seg,
                                tracks_remaining: next_tracks,
                            };
                        } else {
                            self.tracks_count += 1;
                            if self.tracks_count > MAX_TRACKS {
                                return Err(RemuxError::Malformed);
                            }
                            *pos = payload_start;
                            if len > 0 {
                                self.state = StreamState::Skipping {
                                    skip_remaining: len,
                                    return_state: SkipReturn::Tracks {
                                        segment_remaining: next_seg,
                                        tracks_remaining: next_tracks,
                                    },
                                };
                            } else {
                                self.state = StreamState::Tracks {
                                    segment_remaining: next_seg,
                                    tracks_remaining: next_tracks,
                                };
                            }
                        }
                    } else {
                        *pos = payload_start;
                        if len > 0 {
                            self.state = StreamState::Skipping {
                                skip_remaining: len,
                                return_state: SkipReturn::Tracks {
                                    segment_remaining: next_seg,
                                    tracks_remaining: next_tracks,
                                },
                            };
                        } else {
                            self.state = StreamState::Tracks {
                                segment_remaining: next_seg,
                                tracks_remaining: next_tracks,
                            };
                        }
                    }
                }
                StreamState::Cluster {
                    segment_remaining,
                    cluster_remaining,
                } => {
                    if cluster_remaining == Some(0)
                        || (cluster_remaining.is_none() && segment_remaining == Some(0))
                    {
                        self.state = StreamState::Segment {
                            remaining: segment_remaining,
                        };
                        continue;
                    }
                    let active_rem = cluster_remaining.or(segment_remaining);
                    let Some((id, size, payload_start)) =
                        read_scoped_header(&self.buf, *pos, active_rem)?
                    else {
                        return Ok(());
                    };
                    if cluster_remaining.is_none() && is_segment_boundary(id) {
                        self.state = StreamState::Segment {
                            remaining: segment_remaining,
                        };
                        continue;
                    }
                    let header_len = (payload_start - *pos) as u64;
                    let len = size.ok_or(RemuxError::Malformed)?;
                    let len_usize = usize::try_from(len).map_err(|_| RemuxError::Malformed)?;
                    let total = header_len.checked_add(len).ok_or(RemuxError::Malformed)?;
                    if active_rem.is_some_and(|r| total > r) {
                        return Err(RemuxError::Malformed);
                    }
                    let (next_seg, next_cluster) = if cluster_remaining.is_some() {
                        (segment_remaining, cluster_remaining.map(|r| r - total))
                    } else {
                        (segment_remaining.map(|r| r - total), None)
                    };
                    match id {
                        ID_SIMPLE_BLOCK => {
                            let end = payload_start
                                .checked_add(len_usize)
                                .ok_or(RemuxError::Malformed)?;
                            if end > self.buf.len() {
                                return Ok(());
                            }
                            self.max_element = self.max_element.max(end - *pos);
                            let track_num = self.track_num.ok_or(RemuxError::NotOpus)?;
                            let ogg = self.ogg.as_mut().ok_or(RemuxError::NotOpus)?;
                            let mut matched = false;
                            extract_block_with(
                                span(&self.buf, payload_start, end)?,
                                track_num,
                                |frame, samples| {
                                    matched = true;
                                    ogg.push_packet(frame, samples)
                                },
                            )?;
                            if matched {
                                ogg.last_discard_ns = 0;
                            }
                            *pos = end;
                            self.state = StreamState::Cluster {
                                segment_remaining: next_seg,
                                cluster_remaining: next_cluster,
                            };
                        }
                        ID_BLOCK_GROUP => {
                            let end = payload_start
                                .checked_add(len_usize)
                                .ok_or(RemuxError::Malformed)?;
                            if end > self.buf.len() {
                                return Ok(());
                            }
                            self.max_element = self.max_element.max(end - *pos);
                            let track_num = self.track_num.ok_or(RemuxError::NotOpus)?;
                            let ogg = self.ogg.as_mut().ok_or(RemuxError::NotOpus)?;
                            let mut gpos = payload_start;
                            let mut block_span: Option<(usize, usize)> = None;
                            let mut discard: i64 = 0;
                            while gpos < end {
                                let (gid, gsize, gstart) = read_element_header(&self.buf, gpos)?;
                                let gend = known_end(gstart, gsize, end)?;
                                match gid {
                                    ID_BLOCK => block_span = Some((gstart, gend)),
                                    ID_DISCARD_PADDING => {
                                        discard = read_sint(span(&self.buf, gstart, gend)?)?;
                                    }
                                    _ => {}
                                }
                                gpos = gend;
                            }
                            if let Some((bstart, bend)) = block_span {
                                let mut matched = false;
                                extract_block_with(
                                    span(&self.buf, bstart, bend)?,
                                    track_num,
                                    |frame, samples| {
                                        matched = true;
                                        ogg.push_packet(frame, samples)
                                    },
                                )?;
                                if matched {
                                    ogg.last_discard_ns = discard;
                                }
                            }
                            *pos = end;
                            self.state = StreamState::Cluster {
                                segment_remaining: next_seg,
                                cluster_remaining: next_cluster,
                            };
                        }
                        _ => {
                            *pos = payload_start;
                            if len > 0 {
                                self.state = StreamState::Skipping {
                                    skip_remaining: len,
                                    return_state: SkipReturn::Cluster {
                                        segment_remaining: next_seg,
                                        cluster_remaining: next_cluster,
                                    },
                                };
                            } else {
                                self.state = StreamState::Cluster {
                                    segment_remaining: next_seg,
                                    cluster_remaining: next_cluster,
                                };
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
