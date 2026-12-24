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
mod tests {
    use super::*;

    fn decode_hex(hex: &str) -> Vec<u8> {
        let bytes: Vec<u8> = hex.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        assert!(bytes.len().is_multiple_of(2));
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                let s = std::str::from_utf8(pair).unwrap();
                u8::from_str_radix(s, 16).unwrap()
            })
            .collect()
    }

    /// Real 261-byte `audio/webm;codecs=opus` recording produced by headless Chromium 158
    /// `MediaRecorder` (`timeslice=100ms`, 3 unknown-size clusters, 5 × 60 ms Opus packets
    /// = 300 ms, mono 48 kHz, 19-byte `OpusHead`, `duration=N/A` in WebM header).
    const CHROMIUM_WEBM_HEX: &str = "\
1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102\
1853806701ffffffffffffff\
1549a966992ad7b1830f42404d80864368726f6d655741864368726f6d65\
1654ae6bbfaebdd7810173c587d016ff484c098b8381028686415f4f505553\
63a2934f707573486561640101000080bb0000000000e18db584473b80009f810162648120\
1f43b67501ffffffffffffffe78100a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe78178a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe781f0a38c81000080fb03fffefffefffe";

    /// Real 1,041-byte `audio/webm;codecs=opus` file produced by `ffmpeg` / `libopus`
    /// (0.15 s 440 Hz mono sine wave: `SeekHead`, `Void`, `Info`, `Tracks` with
    /// `CodecDelay = 6.5 ms` / `pre_skip = 312`, `Tags`, `Cluster` with 7 `SimpleBlock`s
    /// and 1 `BlockGroup` carrying `DiscardPadding = 3.5 ms` = 168 samples, `Cues`).
    const FFMPEG_WEBM_HEX: &str = "\
1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102\
1853806701000000000003e1\
114d9b74ba4dbb8b53ab841549a96653ac81a14dbb8b53ab841654ae6b53ac81d64dbb8c\
53ab841254c36753ac82014c4dbb8c53ab841c53bb6b53ac8203cb\
ec0100000000000059000000000000000000000000000000000000000000000000000000\
000000000000000000000000000000000000000000000000000000000000000000000000\
0000000000000000000000000000000000000000000000000000\
1549a966b02ad7b1830f42404d808c4c61766636332e312e31303257418c4c6176663633\
2e312e3130324489884063c00000000000\
1654ae6bf1ae0100000000000068d7810173c5888a528ee89ba671fc9c810022b59c8375\
6e648881008686415f4f50555356aa83632ea056bb8404c4b40083810223e3838401312d\
00e1919f8101b58840e77000000000006264811055ee810063a2934f7075734865616401\
01380180bb0000000000\
1254c367fb73739f63c08067c89945a387454e434f44455244878c4c61766636332e312e\
3130327373d663c08b63c5888a528ee89ba671fc67c8a145a387454e434f444552448794\
4c61766336332e312e313032206c69626f70757367c8a145a3884455524154494f4e4487\
9330303a30303a30302e31353830303030303000\
1f43b67541f9e78100\
a3c981000080788201b76c4724ea02466ffab6038c8134d6e85e01eb1bb15eefc97818f2\
0ab32141ccd1a69fe18a9b869d6b81ea049eeb408a2b47502809d0465300744db69f7ac3\
f400f9\
a3bf8100158078a33ff7ac9885035c260a579f8af28d3d6c854cc013ea41b661e777fb77\
14cc5875af3512c7f70b2105785be14678b2f5e27d8fb578fa6929d3cb\
a3b681002980789ba312514500ace3519b7321bcef9187fdc68624663449c8b7d860ecae\
190d7a86c8920e5f8595498285dd463ef694298b\
a3bb81003d80789ba311b41cbf5228817b3996b9647dae7017d4dedf70569539105b150f\
ced14a1212c3cf420f97502ca6f56957cdf7d35bceb5449502\
a3b681005180789ba35f759cfc4933bf71ad8f767cd900c7612842fccc59db7ae52e884e\
c08f5e1c76dd857e13703bd9301679b95dc9029d\
a3b681006580789ba3174bddb6949b04c9f1b57a66de0fd863232476f01dd50d296e4a13\
7dad499b69cf4a5cdbb0dfdb193bfd749883eaa4\
a3bb81007980789ba35f759cfc45ef5f529257cd7c2007fad7a1c801d133a084d2e61c57\
96d1ba154b0938a6026004a4c3785e4cee04da068ba2eb4945\
a0c6a1bb81008d00789c44e5ab96e7ebd90275efadb59227cc6d78f46df700506bd09dc2\
6c87a48d88a3f9a5b2965c72543cc876dc7971e1fd7dec2493ef129b811175a2833567e0\
1c53bb6b91bb8fb38100b78af78101f18201ccf08103";

    struct ParsedPage<'a> {
        flags: u8,
        granule: u64,
        serial: u32,
        seq: u32,
        segments: &'a [u8],
        body: &'a [u8],
    }

    fn parse_ogg_pages(ogg: &[u8]) -> Vec<ParsedPage<'_>> {
        let mut pages = Vec::new();
        let mut pos = 0usize;
        while pos < ogg.len() {
            assert_eq!(&ogg[pos..pos + 4], b"OggS");
            assert_eq!(ogg[pos + 4], 0);
            let flags = ogg[pos + 5];
            let granule = u64::from_le_bytes(ogg[pos + 6..pos + 14].try_into().unwrap());
            let serial = u32::from_le_bytes(ogg[pos + 14..pos + 18].try_into().unwrap());
            let seq = u32::from_le_bytes(ogg[pos + 18..pos + 22].try_into().unwrap());
            let stored_crc = u32::from_le_bytes(ogg[pos + 22..pos + 26].try_into().unwrap());
            let nseg = usize::from(ogg[pos + 26]);
            let segments = &ogg[pos + 27..pos + 27 + nseg];
            let body_len: usize = segments.iter().map(|&b| usize::from(b)).sum();
            let body_start = pos + 27 + nseg;
            let end = body_start + body_len;
            let mut copy = ogg[pos..end].to_vec();
            copy[22..26].fill(0);
            assert_eq!(stored_crc, ogg_crc32(&copy), "CRC mismatch on page {seq}");
            pages.push(ParsedPage {
                flags,
                granule,
                serial,
                seq,
                segments,
                body: &ogg[body_start..end],
            });
            pos = end;
        }
        assert_eq!(pos, ogg.len());
        pages
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::from(id);
        let len = payload.len() as u64;
        if len < 0x7F {
            out.push(0x80 | len as u8);
        } else if len < 0x3FFF {
            out.extend_from_slice(&(0x4000u16 | len as u16).to_be_bytes());
        } else {
            out.extend_from_slice(&(0x1000_0000u32 | len as u32).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    fn minimal_ebml_header() -> Vec<u8> {
        ebml_elem(
            &[0x1A, 0x45, 0xDF, 0xA3],
            &ebml_elem(&[0x42, 0x82], b"webm"),
        )
    }

    #[test]
    fn remuxes_real_chromium_mediarecorder_webm_opus() {
        let webm = decode_hex(CHROMIUM_WEBM_HEX);
        assert_eq!(webm.len(), 261);
        let out = remux(&webm).expect("valid Chromium MediaRecorder WebM/Opus");
        assert_eq!(out.channels, 1);
        assert_eq!(out.pre_skip, 0);
        assert_eq!(out.packets, 5);
        // 5 × 60 ms = 300 ms exact (14,400 samples at 48 kHz).
        assert_eq!(out.duration, Duration::from_millis(300));
        assert!(crate::audio::record::is_ogg_opus(&out.ogg));

        let pages = parse_ogg_pages(&out.ogg);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0].flags, OGG_BOS);
        assert_eq!(pages[0].seq, 0);
        assert_eq!(pages[0].granule, 0);
        assert_eq!(&pages[0].body[..8], b"OpusHead");
        assert_eq!(pages[0].body.len(), 19);

        assert_eq!(pages[1].flags, 0);
        assert_eq!(pages[1].seq, 1);
        assert_eq!(pages[1].granule, 0);
        assert_eq!(&pages[1].body[..8], b"OpusTags");
        assert!(pages[1].body.windows(10).any(|w| w == b"matrix-rat"));
        // Zero browser/encoder metadata leaked from WebM.
        assert!(!out.ogg.windows(6).any(|w| w == b"Chrome"));

        assert_eq!(pages[2].flags, OGG_EOS);
        assert_eq!(pages[2].seq, 2);
        assert_eq!(pages[2].granule, 14_400);
        assert_eq!(pages[2].serial, BITSTREAM_SERIAL);
        assert_eq!(pages[2].segments, &[8, 8, 8, 8, 8]);
    }

    #[test]
    fn remuxes_real_ffmpeg_libopus_honouring_preskip_and_discard_padding() {
        let webm = decode_hex(FFMPEG_WEBM_HEX);
        assert_eq!(webm.len(), 1041);
        let out = remux(&webm).expect("valid ffmpeg libopus WebM");
        assert_eq!(out.channels, 1);
        assert_eq!(out.pre_skip, 312);
        assert_eq!(out.packets, 8);
        // 8 × 960 = 7680 samples - 168 DiscardPadding = 7512 granule;
        // 7512 - 312 pre_skip = 7200 playable samples = 150 ms exact.
        assert_eq!(out.duration, Duration::from_millis(150));
        let pages = parse_ogg_pages(&out.ogg);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[2].flags, OGG_EOS);
        assert_eq!(pages[2].granule, 7512);
        assert!(!out.ogg.windows(4).any(|w| w == b"Lavf"));
    }

    #[test]
    fn synthesizes_opus_head_when_codec_private_absent_and_handles_webkit_style_lacing() {
        // Stereo track 2 without CodecPrivate (CodecDelay = 6.5 ms = 312 samples),
        // interleaved with a non-audio video track 1 that must be skipped, using Xiph,
        // fixed-size, and EBML lacing (TOC 0x78 = Hybrid FB 20 ms, 1 frame = 960 samples).
        let video_track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[1]), // video
                ebml_elem(&[0x86], b"V_VP8"),
            ]
            .concat(),
        );
        let audio_track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[2]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_OPUS"),
                ebml_elem(&[0x56, 0xAA], &[0x63, 0x2E, 0xA0]), // 6,500,000 ns
                ebml_elem(
                    &[0xE1],
                    &[
                        ebml_elem(&[0x9F], &[2]),
                        ebml_elem(&[0xB5], &48_000.0f32.to_be_bytes()),
                    ]
                    .concat(),
                ),
            ]
            .concat(),
        );
        let tracks = ebml_elem(
            &[0x16, 0x54, 0xAE, 0x6B],
            &[video_track, audio_track].concat(),
        );

        // Ignored video block on track 1.
        let vid_block = ebml_elem(&[0xA3], &[0x81, 0x00, 0x00, 0x80, 0xDE, 0xAD]);
        // Xiph-laced block on track 2: 2 frames of 3 bytes and 4 bytes (flags = 0x82).
        let xiph_block = ebml_elem(
            &[0xA3],
            &[
                0x82, 0x00, 0x00, 0x82, 0x01, 0x03, // count-1=1, len0=3
                0x78, 1, 2, 0x78, 3, 4, 5,
            ],
        );
        // Fixed-size laced block on track 2: 2 frames of 2 bytes (flags = 0x84).
        let fixed_block = ebml_elem(&[0xA3], &[0x82, 0x00, 0x28, 0x84, 0x01, 0x78, 9, 0x78, 8]);
        // EBML-laced block on track 2: 3 frames of 2, 4 (+2), 1 bytes (flags = 0x86).
        // Signed 1-byte EBML VINT for +2 = 0x80 | (2 + 63) = 0xC1.
        let ebml_block = ebml_elem(
            &[0xA3],
            &[
                0x82, 0x00, 0x50, 0x86, 0x02, 0x82, 0xC1, // count-1=2, len0=2, delta=+2
                0x78, 1, 0x78, 2, 3, 4, 0x78,
            ],
        );
        let cluster = ebml_elem(
            &[0x1F, 0x43, 0xB6, 0x75],
            &[vid_block, xiph_block, fixed_block, ebml_block].concat(),
        );
        let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
        let file = [minimal_ebml_header(), segment].concat();

        let out = remux(&file).expect("laced stereo WebM");
        assert_eq!(out.channels, 2);
        assert_eq!(out.pre_skip, 312);
        assert_eq!(out.packets, 7); // 2 + 2 + 3
        let pages = parse_ogg_pages(&out.ogg);
        assert_eq!(pages[0].body[9], 2);
        assert_eq!(
            u16::from_le_bytes([pages[0].body[10], pages[0].body[11]]),
            312
        );
        assert_eq!(pages[2].granule, 7 * 960);
    }

    #[test]
    fn splits_long_streams_into_one_second_pages_and_handles_exact_255_and_large_packets() {
        let audio_track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_OPUS"),
            ]
            .concat(),
        );
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &audio_track);
        // 60 packets × 20 ms = 1.2 s -> splits across 2 audio pages (50 + 10 packets).
        let mut cluster_body = Vec::new();
        for i in 0..60usize {
            let mut pkt = vec![0x78u8; if i == 0 { 255 } else { 4 }];
            pkt[0] = 0x78;
            let mut blk = vec![0x81, 0x00, 0x00, 0x80];
            blk.extend_from_slice(&pkt);
            cluster_body.extend_from_slice(&ebml_elem(&[0xA3], &blk));
        }
        let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster_body);
        let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[tracks, cluster].concat());
        let file = [minimal_ebml_header(), segment].concat();

        let out = remux(&file).expect("multi-page WebM");
        assert_eq!(out.duration, Duration::from_millis(1200));
        let pages = parse_ogg_pages(&out.ogg);
        assert_eq!(pages.len(), 4); // OpusHead, OpusTags, 50-pkt audio, 10-pkt EOS audio
        assert_eq!(pages[2].granule, 48_000);
        assert_eq!(pages[2].segments[0..2], [255, 0]); // exact multiple of 255 terminates with 0
        assert_eq!(pages[3].flags, OGG_EOS);
        assert_eq!(pages[3].granule, 57_600);
    }

    #[test]
    fn opus_toc_samples_match_rfc6716_and_reject_invalid() {
        assert_eq!(opus_packet_samples(&[0x00]), Ok(480)); // SILK NB 10 ms × 1
        assert_eq!(opus_packet_samples(&[0x0D]), Ok(1920)); // SILK NB 20 ms × 2
        assert_eq!(opus_packet_samples(&[0x18]), Ok(2880)); // SILK NB 60 ms × 1
        assert_eq!(opus_packet_samples(&[0x60]), Ok(480)); // Hybrid SWB 10 ms × 1
        assert_eq!(opus_packet_samples(&[0x78]), Ok(960)); // Hybrid FB 20 ms × 1
        assert_eq!(opus_packet_samples(&[0x80]), Ok(120)); // CELT NB 2.5 ms × 1
        assert_eq!(opus_packet_samples(&[0x88]), Ok(240)); // CELT NB 5 ms × 1
        assert_eq!(opus_packet_samples(&[0xFB, 0x03]), Ok(2880)); // CELT FB 20 ms × 3
        assert_eq!(opus_packet_samples(&[]), Err(RemuxError::InvalidPacket));
        assert_eq!(opus_packet_samples(&[0xFB]), Err(RemuxError::InvalidPacket)); // missing count
        assert_eq!(
            opus_packet_samples(&[0xFB, 0x00]),
            Err(RemuxError::InvalidPacket)
        );
        // 7 × 20 ms = 140 ms > 120 ms RFC 6716 cap.
        assert_eq!(
            opus_packet_samples(&[0xFB, 0x07]),
            Err(RemuxError::InvalidPacket)
        );
    }

    #[test]
    fn rejects_corrupt_non_opus_truncated_and_oversized_inputs() {
        assert_eq!(remux(b"").unwrap_err(), RemuxError::Malformed);
        assert_eq!(remux(b"OggSnotwebm").unwrap_err(), RemuxError::Malformed);
        let good = decode_hex(CHROMIUM_WEBM_HEX);
        // Truncating mid-block fails cleanly without panicking.
        for cut in [1, 4, 16, 40, good.len() - 1] {
            assert!(remux(&good[..cut]).is_err(), "cut={cut}");
        }
        // Output bound enforced.
        assert_eq!(remux_bounded(&good, 100).unwrap_err(), RemuxError::TooLarge);
        // Non-Opus audio track rejected with NotOpus.
        let vorbis = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_VORBIS"),
            ]
            .concat(),
        );
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &vorbis);
        let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &tracks);
        assert_eq!(
            remux(&[minimal_ebml_header(), seg].concat()).unwrap_err(),
            RemuxError::NotOpus
        );
        // Redacted Debug never dumps audio bytes.
        let out = remux(&good).unwrap();
        let dbg = format!("{out:?}");
        assert!(
            dbg.contains("ogg_len") && dbg.contains("duration_ms: 300"),
            "{dbg}"
        );
    }

    /// Real 1,312-byte `audio/webm;codecs=opus` recording captured headlessly from
    /// Firefox 158.0.1 (`getUserMedia` fake microphone + `MediaRecorder.start(100)`,
    /// 3 timeslice chunks of `[688, 386, 238]` bytes). Exercises Gecko/libwebm quirks not
    /// seen in Chromium or ffmpeg: 8-byte VINT sizes on EBML/SeekHead/Info/Tracks/Audio,
    /// empty 0-byte `SeekHead`, `Duration = 0.0`, `TrackNumber = 2`, 4-byte `SimpleBlock`
    /// VINT sizes (`a3 100000xx`), `CodecDelay = 6.5 ms` (`pre_skip = 312`), `44100 Hz`
    /// float64 `SamplingFrequency`, `CodecName = "OPUS"`, and `QTmuxingAppLibWebM-0.0.1`.
    const FIREFOX_WEBM_HEX: &str = "\
1a45dfa3010000000000001f4286810142f7810142f2810442f381084282847765626d4287810242858102\
1853806701ffffffffffffff\
114d9b740100000000000000\
1549a96601000000000000492ad7b1830f42404489880000000000000000\
4d809851546d7578696e674170704c69625765624d2d302e302e31\
574199515477726974696e674170704c69625765624d2d302e302e31\
1654ae6b0100000000000060ae0100000000000057d7810273c584e44af2f0838102\
56aa8400632ea056bb8404c4b4008686415f4f505553\
63a2934f707573486561640101380144ac0000000000258688844f505553\
e1010000000000000db58840e58880000000009f8101\
1f43b67501ffffffffffffffe78106\
a31000005f820000007882b4520b9a46c71fda74eed3f458f7438c0fd9c0998382ac19e40075ab6442b29f0bd034753a2a7e495423e1046128b4f93fc33b0eebbb35fe44fa9b25543e969b5292aff8ec78c1d70f3b19fb19e31953e02d15e235692dcace\
a31000004d82001400789be5e2164f20ba396a5282862d4344320abf8c2399a43be655c840b559652c93beaafc14f67dfa1973cd48397ec5e73b0f04bd960afe000af4eea6c55de2583a4426481e18e2b389\
a31000004982002800789946efa44117f63e8b3119b5e04d5fde87de1f017b6708e17c0f23d446b6c1f7939bc575371e7edc1eaa30d07390eb8a74a03eaa1e7f1319a91d6af81024014818e70e4e\
a31000004682003c00789946efa44117f63e8b31199b5d1505cd85edaaf28fcdbdb7095312205f9e5caebd449daba461268160d3c465949241f3d6b93cb68a7b8b89c42c50518418e6fb4d\
a31000004982005000789946efa44117f63e8b310e6c348f3176089e54e4288e1f6e279e311922224e37bd426473542b5e3ef595d8b9b563817c04529898ffbbed14d1ec538858a06df098a0570d\
a31000004882006400789946efa44117f63e8b310e60d5c35d62e9245e7d484ee604c2d483c2682fb9451f7343e1a9acff6f7ad35312333736b369dafb5e1f7768951ecf6014a05c2c26b9074d\
a31000004982007800789946efa44117f63e8b3119b5399cc5a01cd3da3d24eaebeb109cac15ae9b775584ce815866dab0e43f83e7a8b2c760a77b57315096fe4e215ec548f3a3d01c913a7b69cd\
a31000004782008c00789946efa44117f63e8b310ca7be7768aa9429dd2f4a03655e65d0119335caced5f340be9be420c4b95ef7b9c85fc6996b8ec59c42ce8bd1e74f62acc30280c10e2e4d\
a3100000498200a000789946efa44117f63e8b311834b2494738aa8be8b0c48af0f25d6c72ed084b76504d09b1bc1de071272c3dd1164089c46d25372a2c30b19ec4d3a2f834cc5959663108b60c\
a3100000488200b400789946efa44117f63e8b3124a2afa59159da2fd6fcc0a0560f478f10422ab3e4dce844e2a942d50b5ea23190f867162a47a774bf509a1ec4d3a2f2a3bc8ddd663108b64d\
a3100000488200c800789946efa44117f63e8b31199b72f68973601b21e66dda8bec5dd7183bcf1bdca056dc118638f60cf1860f66aba247a2067b5221653541926f626479d4507c2618e70b4d\
a3100000458200dc00789946efa44117f63bfcaca55c1a7f9cf1908f58235b977e9f5f6dca92c4086a1b6fa235512420b1f7a2df7dcdcc82558c7e3c6f6269d178e6641f577014b9028c\
a3100000528200f000789c52f77d1ee385d4a6929d1573ca39982d31ca153ee7d6877e170face4ece93d4005f55dd44c535d20db963919ca1ff26343257ceb47b0272c52b2ed9d6e1685160107dd5490c67426c1d93b3b";

    #[test]
    fn remuxes_real_firefox_mediarecorder_fixture_with_exact_duration_and_no_tags() {
        let webm = decode_hex(FIREFOX_WEBM_HEX);
        assert_eq!(webm.len(), 1_312);
        let out = remux(&webm).expect("valid Firefox MediaRecorder WebM/Opus");
        assert_eq!(out.channels, 1);
        assert_eq!(out.pre_skip, 312);
        assert_eq!(out.packets, 13);
        // 13 x 20 ms (12,480 samples) - 312 pre_skip = 12,168 samples @ 48 kHz = 253.5 ms.
        assert_eq!(out.duration, Duration::from_micros(253_500));
        assert!(crate::audio::record::is_ogg_opus(&out.ogg));

        let pages = parse_ogg_pages(&out.ogg);
        assert_eq!(pages.len(), 3);
        assert_eq!(&pages[0].body[..8], b"OpusHead");
        assert_eq!(&pages[1].body[..8], b"OpusTags");
        assert!(pages[1].body.windows(10).any(|w| w == b"matrix-rat"));
        assert_eq!(pages[2].flags, OGG_EOS);
        assert_eq!(pages[2].granule, 12_480);
        // Zero Gecko / libwebm tags leaked into Ogg output.
        for tag in [
            b"LibWebM".as_slice(),
            b"QTmux",
            b"QTwrit",
            b"Firefox",
            b"Gecko",
        ] {
            assert!(
                !out.ogg.windows(tag.len()).any(|w| w == tag),
                "leaked tag {tag:?}"
            );
        }
    }

    #[test]
    fn salvage_stops_at_last_complete_block_on_mid_block_and_mid_group_cuts() {
        // Exhaustively cut Chromium (multi-cluster) and Firefox (timeslice) fixtures at
        // every single byte boundary past the first complete packet.
        for (name, hex, expected_total) in [
            ("chromium", CHROMIUM_WEBM_HEX, 5usize),
            ("firefox", FIREFOX_WEBM_HEX, 13usize),
        ] {
            let webm = decode_hex(hex);
            let mut first_ok = None;
            let mut prev_packets = 0usize;
            for cut in 1..webm.len() {
                match remux_salvage_bounded(&webm[..cut], DEFAULT_MAX_OUTPUT) {
                    Ok(out) => {
                        first_ok.get_or_insert(cut);
                        assert!(
                            out.packets >= prev_packets && out.packets <= expected_total,
                            "{name} cut={cut}: packets={} prev={prev_packets}",
                            out.packets
                        );
                        assert!(
                            crate::audio::record::is_ogg_opus(&out.ogg),
                            "{name} cut={cut}"
                        );
                        assert!(!parse_ogg_pages(&out.ogg).is_empty(), "{name} cut={cut}");
                        prev_packets = out.packets;
                    }
                    Err(err) => {
                        assert!(
                            first_ok.is_none(),
                            "{name} cut={cut} failed after first complete block ({first_ok:?}): {err:?}"
                        );
                    }
                }
            }
            assert!(first_ok.is_some(), "{name} never salvaged any prefix");
            assert_eq!(
                prev_packets,
                expected_total - 1,
                "{name} last cut before EOF"
            );
            // Strict mode MUST reject cutting 1 byte before EOF.
            assert_eq!(
                remux(&webm[..webm.len() - 1]).unwrap_err(),
                RemuxError::Malformed,
                "{name} strict mode accepted truncated tail"
            );
        }

        // Real Firefox timeslice chunk prefixes ([688, 386, 238]) also salvage cleanly.
        let ff = decode_hex(FIREFOX_WEBM_HEX);
        let c1 = remux_salvage_bounded(&ff[..688], DEFAULT_MAX_OUTPUT).expect("ff chunk 1");
        let c12 =
            remux_salvage_bounded(&ff[..688 + 386], DEFAULT_MAX_OUTPUT).expect("ff chunks 1+2");
        assert!(c1.packets >= 4 && c12.packets > c1.packets && c12.packets < 13);

        // Mid-BlockGroup truncation inside an unknown-size Cluster preserves the previous
        // complete BlockGroup (including its DiscardPadding) and drops the partial second.
        let opus_head = [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0,
        ];
        let track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_OPUS"),
                ebml_elem(&[0x63, 0xA2], &opus_head),
            ]
            .concat(),
        );
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
        // 20 ms mono Opus packet (TOC 0xF8 = 960 samples).
        let pkt = [0x81, 0x00, 0x00, 0x00, 0xF8, 0xFF, 0xFE];
        // DiscardPadding = 5,000,000 ns (240 samples @ 48 kHz = 5 ms) on block group 1.
        let discard_5ms: [u8; 4] = 5_000_000i32.to_be_bytes();
        let bg1 = ebml_elem(
            &[0xA0],
            &[
                ebml_elem(&[0xA1], &pkt),
                ebml_elem(&[0x75, 0xA2], &discard_5ms),
            ]
            .concat(),
        );
        let bg2 = ebml_elem(&[0xA0], &ebml_elem(&[0xA1], &pkt));
        let mut stream = minimal_ebml_header();
        stream.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        stream.extend_from_slice(&tracks);
        stream.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        stream.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
        stream.extend_from_slice(&bg1);
        stream.extend_from_slice(&bg2);
        let cut_mid_bg2 = stream.len() - 4;
        assert_eq!(
            remux(&stream[..cut_mid_bg2]).unwrap_err(),
            RemuxError::Malformed
        );
        let salvaged_bg = remux_salvage_bounded(&stream[..cut_mid_bg2], DEFAULT_MAX_OUTPUT)
            .expect("salvaged block group 1");
        assert_eq!(salvaged_bg.packets, 1);
        // 20 ms - 5 ms DiscardPadding = 15 ms exact (720 samples @ 48 kHz).
        assert_eq!(salvaged_bg.duration, Duration::from_millis(15));

        // Corrupt invalid EBML byte (0x00) inside an unknown-size Cluster is NOT EOF
        // truncation and MUST still fail with Malformed even in salvage mode.
        let mut corrupt = decode_hex(CHROMIUM_WEBM_HEX);
        corrupt.push(0x00);
        assert_eq!(
            remux_salvage_bounded(&corrupt, DEFAULT_MAX_OUTPUT).unwrap_err(),
            RemuxError::Malformed
        );
    }

    #[test]
    fn streaming_remux_matches_slice_remux_byte_for_byte_across_chunk_splits() {
        let fixtures = [
            ("chromium", decode_hex(CHROMIUM_WEBM_HEX)),
            ("ffmpeg", decode_hex(FFMPEG_WEBM_HEX)),
            ("firefox", decode_hex(FIREFOX_WEBM_HEX)),
        ];

        for (name, webm) in &fixtures {
            let expected = remux_bounded(webm, DEFAULT_MAX_OUTPUT).expect(name);
            for chunk_size in [1usize, 3, 7, 19, 64, 256, webm.len()] {
                let mut stream =
                    WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, webm.len());
                for chunk in webm.chunks(chunk_size) {
                    stream.push(chunk).expect(name);
                }
                let got = stream.finish(false).expect(name);
                assert_eq!(got.ogg, expected.ogg, "{name} chunk_size={chunk_size}");
                assert_eq!(got.duration, expected.duration);
                assert_eq!(got.channels, expected.channels);
                assert_eq!(got.pre_skip, expected.pre_skip);
                assert_eq!(got.packets, expected.packets);
            }

            // Truncated tail rejected strictly, salvaged identically to `remux_salvage_bounded`.
            let truncated = &webm[..webm.len() - 5];
            let expected_salvage =
                remux_salvage_bounded(truncated, DEFAULT_MAX_OUTPUT).expect(name);
            let mut strict =
                WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, truncated.len());
            for chunk in truncated.chunks(13) {
                strict.push(chunk).expect(name);
            }
            assert_eq!(strict.finish(false).unwrap_err(), RemuxError::Malformed);

            let mut salvage =
                WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, truncated.len());
            for chunk in truncated.chunks(13) {
                salvage.push(chunk).expect(name);
            }
            let got_salvage = salvage.finish(true).expect(name);
            assert_eq!(got_salvage.ogg, expected_salvage.ogg);
            assert_eq!(got_salvage.duration, expected_salvage.duration);
            assert_eq!(got_salvage.packets, expected_salvage.packets);
        }

        // Corrupt 0x00 trailing byte fails immediately even in salvage mode.
        let mut corrupt = decode_hex(CHROMIUM_WEBM_HEX);
        corrupt.push(0x00);
        let mut s = WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, corrupt.len());
        assert_eq!(s.push(&corrupt).unwrap_err(), RemuxError::Malformed);

        // Input cap enforced during streaming push without buffering past `max_input`.
        let webm = decode_hex(CHROMIUM_WEBM_HEX);
        let mut capped = WebmOpusStream::new(64, DEFAULT_MAX_OUTPUT, 64);
        let mut err = None;
        for chunk in webm.chunks(16) {
            if let Err(e) = capped.push(chunk) {
                err = Some(e);
                break;
            }
        }
        assert_eq!(err, Some(RemuxError::TooLarge));
    }

    #[test]
    fn streaming_remux_keeps_scratch_buffer_tiny_on_multi_megabyte_recording() {
        // Build a ~2.5 MiB streaming WebM/Opus recording (2,500 clusters × ~1 KiB each)
        // and stream it in 8 KiB chunks (matching MediaRecorder's 1 s chunks at 64 kbps).
        // The rolling EBML scratch buffer must stay O(one chunk) instead of holding the full
        // recording alongside the Ogg output (A1-6).
        let opus_head = [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0,
        ];
        let track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_OPUS"),
                ebml_elem(&[0x63, 0xA2], &opus_head),
            ]
            .concat(),
        );
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
        // 20 ms mono Opus packet (~160 bytes = 64 kbps).
        let mut pkt = vec![0x81, 0x00, 0x00, 0x00, 0xF8];
        pkt.extend(std::iter::repeat_n(0xABu8, 155));
        let simple_block = ebml_elem(&[0xA3], &pkt);

        let mut cluster = vec![
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        cluster.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
        for _ in 0..8 {
            cluster.extend_from_slice(&simple_block);
        }

        let total_clusters = 1_800usize; // ~2.4 MiB total
        let estimated_total = 256 + cluster.len() * total_clusters;
        let mut stream =
            WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, estimated_total);

        let mut header = minimal_ebml_header();
        header.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        header.extend_from_slice(&tracks);
        stream.push(&header).unwrap();

        // Feed in 8 KiB chunks (without ever allocating the full 2.4 MiB WebM buffer!).
        let mut staging = Vec::with_capacity(16 * 1024);
        for _ in 0..total_clusters {
            staging.extend_from_slice(&cluster);
            while staging.len() >= 8 * 1024 {
                let piece: Vec<u8> = staging.drain(..8 * 1024).collect();
                stream.push(&piece).unwrap();
            }
        }
        if !staging.is_empty() {
            stream.push(&staging).unwrap();
        }
        let peak_buf = stream.peak_buf_bytes();
        let out = stream.finish(false).expect("stream finished");
        assert_eq!(out.packets, total_clusters * 8);
        assert!(out.ogg.len() > 2 * 1024 * 1024);
        assert!(
            peak_buf <= 16 * 1024,
            "streaming remuxer scratch buffer grew to {peak_buf} bytes (expected <= 16 KiB for >2 MiB recording)"
        );
    }

    /// Exhaustive every-cut salvage sweep (`images N5` / remuxer review): cuts every real
    /// recording fixture at every single byte offset `0..=len` and verifies `WebmOpusStream`
    /// salvage matches `remux_salvage_bounded` identically (both Ok/Err and byte-for-byte
    /// Ogg output) across multiple chunk sizes.
    #[test]
    fn streaming_salvage_matches_slice_salvage_at_every_cut_of_all_fixtures() {
        let fixtures = [
            ("chromium", decode_hex(CHROMIUM_WEBM_HEX)),
            ("ffmpeg", decode_hex(FFMPEG_WEBM_HEX)),
            ("firefox", decode_hex(FIREFOX_WEBM_HEX)),
        ];
        for (name, webm) in &fixtures {
            for cut in 0..=webm.len() {
                let prefix = &webm[..cut];
                let expected = remux_salvage_bounded(prefix, DEFAULT_MAX_OUTPUT);
                for chunk_size in [1usize, 17, prefix.len().max(1)] {
                    let mut stream =
                        WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, prefix.len());
                    let mut push_err = None;
                    for chunk in prefix.chunks(chunk_size) {
                        if let Err(err) = stream.push(chunk) {
                            push_err = Some(err);
                            break;
                        }
                    }
                    assert!(
                        stream.peak_buf_bytes() <= prefix.len(),
                        "{name} cut={cut} peak_buf {} > {}",
                        stream.peak_buf_bytes(),
                        prefix.len()
                    );
                    let got = match push_err {
                        Some(err) => Err(err),
                        None => stream.finish(true),
                    };
                    match (&expected, &got) {
                        (Ok(exp), Ok(actual)) => {
                            assert_eq!(
                                actual.ogg, exp.ogg,
                                "{name} cut={cut} chunk={chunk_size} ogg mismatch"
                            );
                            assert_eq!(actual.duration, exp.duration);
                            assert_eq!(actual.packets, exp.packets);
                        }
                        (Err(_), Err(_)) => {}
                        _ => panic!(
                            "{name} cut={cut} chunk={chunk_size}: expected {expected:?}, got {got:?}"
                        ),
                    }
                }
            }
        }
    }

    /// Regression test for parent-boundary validation in salvage mode: a truncated
    /// known-size `Cluster` or `Segment` whose child element declares a length extending
    /// past the parent's declared end is malformed EBML (not EOF truncation), so both
    /// `remux_salvage_bounded` and `WebmOpusStream::finish(true)` must reject it with
    /// `RemuxError::Malformed`.
    #[test]
    fn salvage_rejects_child_declaring_size_past_known_parent_end() {
        let opus_head = [
            b'O', b'p', b'u', b's', b'H', b'e', b'a', b'd', 1, 1, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0,
        ];
        let track = ebml_elem(
            &[0xAE],
            &[
                ebml_elem(&[0xD7], &[1]),
                ebml_elem(&[0x83], &[2]),
                ebml_elem(&[0x86], b"A_OPUS"),
                ebml_elem(&[0x63, 0xA2], &opus_head),
            ]
            .concat(),
        );
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &track);
        let valid_block = ebml_elem(&[0xA3], &[0x81, 0x00, 0x00, 0x00, 0xF8, 0x11, 0x22]);

        // Case 1: known-size Cluster (declared 40 bytes) cut short after a valid packet and
        // a trailing unknown child element (0xBA) declaring 100 bytes (> remaining Cluster).
        let mut cluster_body = Vec::new();
        cluster_body.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
        cluster_body.extend_from_slice(&valid_block);
        // Element 0xBA with 1-byte VINT size 100 (0x80 | 100 = 0xE4), truncated to 4 bytes.
        cluster_body.extend_from_slice(&[0xBA, 0xE4, 0x00, 0x01, 0x02, 0x03]);
        let mut overrun_cluster = minimal_ebml_header();
        // Known-size Segment declaring 120 bytes (cut short at EOF).
        overrun_cluster.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | 120]);
        overrun_cluster.extend_from_slice(&tracks);
        // Known-size Cluster declaring 40 bytes (cut short at EOF).
        overrun_cluster.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x80 | 40]);
        overrun_cluster.extend_from_slice(&cluster_body);

        assert_eq!(
            remux_salvage_bounded(&overrun_cluster, DEFAULT_MAX_OUTPUT).err(),
            Some(RemuxError::Malformed)
        );
        let mut stream = WebmOpusStream::new(
            DEFAULT_MAX_OUTPUT,
            DEFAULT_MAX_OUTPUT,
            overrun_cluster.len(),
        );
        let stream_res = stream
            .push(&overrun_cluster)
            .and_then(|()| stream.finish(true));
        assert_eq!(stream_res.err(), Some(RemuxError::Malformed));

        // Case 2: known-size Segment (declared `tracks.len() + 30` bytes) cut short after a
        // known-size Cluster claiming 100 bytes (> remaining Segment) containing a valid packet.
        let seg_declared = (tracks.len() + 30) as u8;
        let mut overrun_seg = minimal_ebml_header();
        overrun_seg.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | seg_declared]);
        overrun_seg.extend_from_slice(&tracks);
        overrun_seg.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0x80 | 100]);
        overrun_seg.extend_from_slice(&ebml_elem(&[0xE7], &[0]));
        overrun_seg.extend_from_slice(&valid_block);

        assert_eq!(
            remux_salvage_bounded(&overrun_seg, DEFAULT_MAX_OUTPUT).err(),
            Some(RemuxError::Malformed)
        );
        let mut stream =
            WebmOpusStream::new(DEFAULT_MAX_OUTPUT, DEFAULT_MAX_OUTPUT, overrun_seg.len());
        let stream_res = stream.push(&overrun_seg).and_then(|()| stream.finish(true));
        assert_eq!(stream_res.err(), Some(RemuxError::Malformed));
    }
}
