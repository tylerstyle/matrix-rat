//! What is Opus' own: how long a packet is, by its first byte, and the two headers that stand
//! before the sound in an Ogg file.

use super::RemuxError;
use super::elements::OpusTrack;

/// Ogg/Opus granule clock rate mandated by RFC 7845 §4 (always 48 kHz, regardless of
/// the microphone's input sample rate).
pub const OPUS_CLOCK_HZ: u64 = 48_000;

/// Validates or synthesizes an RFC 7845 §5.1 `OpusHead` identification packet.
pub(super) fn build_opus_head(track: &OpusTrack<'_>) -> Result<(Vec<u8>, u8, u16), RemuxError> {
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
pub(super) fn build_opus_tags() -> Vec<u8> {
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

pub(super) fn ns_to_opus_samples(ns: u64) -> u64 {
    let scaled = (u128::from(ns) * u128::from(OPUS_CLOCK_HZ) + 500_000_000) / 1_000_000_000;
    u64::try_from(scaled).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests;
