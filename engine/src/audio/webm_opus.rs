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
//!
//! | File | Holds |
//! |---|---|
//! | `elements.rs` | reading WebM: elements, the track with the sound, the packets of a block |
//! | `opus.rs` | how long a packet is, and the two headers before the sound |
//! | `ogg.rs` | writing Ogg: pages and their checksums |
//! | `whole.rs` | a recording rewritten in one go |
//! | `stream.rs` | a recording rewritten while it comes in |
//!
//! Here is what the last two give ([`Remuxed`]), why they may not ([`RemuxError`]), and how much
//! they take.

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

mod elements;
mod ogg;
mod opus;
mod stream;
mod whole;

use std::fmt;
use std::time::Duration;

pub use stream::WebmOpusStream;
pub use whole::{remux_bounded, remux_salvage_bounded};

/// Maximum Opus packets accepted in one recording (10 min at 2.5 ms minimum frame is
/// 240,000 packets; typical 20 ms frames are 30,000).
const MAX_PACKETS: usize = 500_000;

/// Default maximum Ogg output size (16 MiB — 10 minutes of voice Opus at 128 kbps is
/// ~9.6 MB; typical 24–48 kbps is 1.8–3.6 MB).
pub const DEFAULT_MAX_OUTPUT: usize = 16 << 20;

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

#[cfg(test)]
mod tests;
