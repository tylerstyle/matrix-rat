//! A recording rewritten in one go, with all of its bytes there.

use std::time::Duration;

use super::elements::{
    ID_ATTACHMENTS, ID_BLOCK, ID_BLOCK_GROUP, ID_CHAPTERS, ID_CLUSTER, ID_CRC32, ID_CUES,
    ID_DISCARD_PADDING, ID_EBML, ID_INFO, ID_SEEK_HEAD, ID_SEGMENT, ID_SIMPLE_BLOCK, ID_TAGS,
    ID_TRACK_ENTRY, ID_TRACKS, ID_VOID, MAX_TRACKS, OpusTrack, ReadErr, check_ebml_header,
    extract_block_with, is_segment_boundary, known_end, known_end_scoped, parse_track_entry,
    read_element_header, read_element_header_checked, read_sint, span,
};
use super::ogg::write_ogg;
use super::opus::{OPUS_CLOCK_HZ, build_opus_head, ns_to_opus_samples};
use super::{MAX_PACKETS, RemuxError, Remuxed};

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

#[cfg(test)]
mod tests;
