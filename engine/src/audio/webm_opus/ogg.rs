//! Writing Ogg: pages of about a second with their checksums, from a list of packets or from one
//! packet after the other.

use super::opus::{OPUS_CLOCK_HZ, build_opus_tags, ns_to_opus_samples};
use super::{MAX_PACKETS, RemuxError};

/// Target maximum decoded samples per Ogg audio page (~1 s, per RFC 7845 §4).
const PAGE_TARGET_SAMPLES: u64 = OPUS_CLOCK_HZ;

/// Fixed deterministic logical bitstream serial (`"MRV1"`). Voice notes hold a single
/// logical stream, so no clock or random state is needed or leaked.
pub(super) const BITSTREAM_SERIAL: u32 = 0x4D52_5631;

/// Ogg page header flags (RFC 3533 §6).
const OGG_CONTINUED: u8 = 0x01;

pub(super) const OGG_BOS: u8 = 0x02;

pub(super) const OGG_EOS: u8 = 0x04;

pub(super) fn write_ogg(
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
pub(super) fn ogg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in bytes {
        let idx = ((crc >> 24) as u8 ^ b) as usize;
        crc = (crc << 8) ^ OGG_CRC_TABLE[idx];
    }
    crc
}

/// Incremental Ogg/Opus page emitter that holds only one pending trailing packet (so the
/// final packet receives `OGG_EOS` and `DiscardPadding`) and flushes completed ~1 s Ogg
/// pages straight into `OggWriter::out`.
pub(super) struct OggStreamWriter {
    writer: OggWriter,
    page_segments: Vec<u8>,
    page_body: Vec<u8>,
    page_samples: u64,
    page_granule: u64,
    total_samples: u64,
    pub(super) packets_seen: usize,
    pending_packet: Vec<u8>,
    pending_samples: Option<u64>,
    pub(super) last_discard_ns: i64,
}

impl OggStreamWriter {
    pub(super) fn new(
        opus_head: &[u8],
        max_output: usize,
        size_hint: usize,
    ) -> Result<Self, RemuxError> {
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

    pub(super) fn push_packet(&mut self, frame: &[u8], samples: u64) -> Result<(), RemuxError> {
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

    pub(super) fn finish(mut self) -> Result<(Vec<u8>, u64, usize), RemuxError> {
        let Some(last_samples) = self.pending_samples.take() else {
            return Err(RemuxError::Empty);
        };
        let last_packet = std::mem::take(&mut self.pending_packet);
        self.emit_packet(&last_packet, last_samples, true)?;
        Ok((self.writer.out, self.page_granule, self.packets_seen))
    }
}

#[cfg(test)]
mod tests;
