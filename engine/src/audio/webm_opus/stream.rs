//! A recording rewritten while it comes in, piece by piece: what is done with is let go at once, so
//! that only the Ogg file grows. It gives the same bytes as `whole.rs`.

use std::fmt;
use std::time::Duration;

use super::elements::{
    ID_BLOCK, ID_BLOCK_GROUP, ID_CLUSTER, ID_CRC32, ID_DISCARD_PADDING, ID_EBML, ID_SEGMENT,
    ID_SIMPLE_BLOCK, ID_TRACK_ENTRY, ID_TRACKS, ID_VOID, MAX_TRACKS, ReadErr, check_ebml_header,
    extract_block_with, is_segment_boundary, known_end, parse_track_entry, read_element_header,
    read_element_header_checked, read_sint, span,
};
use super::ogg::OggStreamWriter;
use super::opus::{OPUS_CLOCK_HZ, build_opus_head};
use super::{RemuxError, Remuxed};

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
