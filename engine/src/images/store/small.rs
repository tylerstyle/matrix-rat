//! What room pictures ([`super::avatars`]) and custom emoji ([`super::emotes`]) have in common:
//! one small picture and its state, its limits, and how long to wait after a failure.

use std::time::Duration;

use super::REQUEST_TIMEOUT;
use super::encoding::Encoded;
use crate::images::Pixels;
use crate::time::Instant;

/// Compressed byte threshold above which a browser avatar is re-encoded to a compact `<= 96×96`
/// static PNG via `OsRequest::DownscaleAvatar` instead of keeping padded original bytes in
/// wasm and `blob:` caches.
pub(super) const AVATAR_REENCODE_BYTES: usize = 64 * 1024;

/// Largest avatar dimension handed directly to browser `<img src="blob:...">` without
/// asynchronous `createImageBitmap` downscaling. Server thumbnails are `96×96`; larger
/// un-thumbnailed fallbacks rescale to `96×96` off wasm linear memory first.
const AVATAR_DIRECT_MAX_SIDE: u32 = 512;

/// A custom emoji picture that failed is fetched again, when it is drawn again, after
/// this long; each failure in a row doubles it, up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(60);

const RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// A small picture by its `mxc://` address: a room's or a person's picture, or a
/// custom emoji.
pub(super) struct Small {
    pub(super) state: SmallState,
    /// The frame it was last drawn in.
    pub(super) used: u64,
    /// How many fetches failed in a row.
    pub(super) failures: u32,
    /// How many browser downscale decode timeouts happened for this avatar in this session.
    pub(super) timeouts: u32,
}

impl Small {
    /// The fetch failed: the picture is not asked for again before [`retry_wait`].
    pub(super) fn fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
        self.state = SmallState::Failed {
            retry_at: Instant::now() + retry_wait(self.failures),
        };
    }

    /// The memory its pixels take, and what was made of them for the terminal.
    pub(super) fn bytes(&self) -> usize {
        match &self.state {
            SmallState::Ready { pixels, encoded } => {
                pixels.as_bytes().len() + encoded.iter().map(|made| made.bytes).sum::<usize>()
            }
            SmallState::Loading { .. }
            | SmallState::Failed { .. }
            | SmallState::RetryLater { .. }
            | SmallState::BrowserReady { .. } => 0,
        }
    }

    /// Asked for, and not given up on: the worker may still answer.
    pub(super) fn on_its_way(&self) -> bool {
        matches!(self.state, SmallState::Loading { since } if since.elapsed() < REQUEST_TIMEOUT)
    }
}

/// The pause after the `failures`th failure in a row: [`RETRY_FIRST`], doubling.
fn retry_wait(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(RETRY_MAX)
}

/// Compressed avatar payload kept for browser `<img>` `blob:` URL creation (no RGBA
/// pixel decode or PNG re-encode in wasm).
pub(super) struct BrowserAvatar {
    pub(super) bytes: Vec<u8>,
    pub(super) mime: &'static str,
}

/// Whether a header-checked browser avatar must be re-encoded through
/// `OsRequest::DownscaleAvatar` into a compact `<= 96×96` static PNG before caching:
/// - dimensions exceed [`AVATAR_DIRECT_MAX_SIDE`] (`512 px`),
/// - compressed bytes exceed [`AVATAR_REENCODE_BYTES`] (`64 KiB`, e.g. padded 1×1 PNG), or
/// - format can animate (`image/gif`, `image/webp`, or APNG with an `acTL` chunk), keeping
///   avatars still (first frame) so they do not burn phone CPU/battery.
pub(super) fn needs_browser_avatar_reencode(
    bytes: &[u8],
    mime: &str,
    original: (u32, u32),
) -> bool {
    original.0 > AVATAR_DIRECT_MAX_SIDE
        || original.1 > AVATAR_DIRECT_MAX_SIDE
        || bytes.len() > AVATAR_REENCODE_BYTES
        || matches!(mime, "image/gif" | "image/webp")
        || (mime == "image/png" && crate::images::is_animated_png(bytes))
}

/// Why a browser [`OsRequest::DownscaleAvatar`] job did not produce PNG bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarScaleError {
    /// Queue full, transient borrow, Blob, or canvas contention: retry with exponential
    /// backoff without a per-session cap.
    RetryLater,
    /// Downscale decode timed out: retry with exponential backoff up to
    /// [`AVATAR_TIMEOUT_RETRIES_MAX`] attempts per session, then mark the avatar failed
    /// so a permanently hanging decode cannot monopolize the single downscale slot.
    TimedOut,
    /// Permanent decode failure on the bytes themselves.
    Failed,
}

/// Maximum consecutive downscale decode timeouts per avatar before marking it failed
/// for the rest of the session.
pub(super) const AVATAR_TIMEOUT_RETRIES_MAX: u32 = 3;

pub(super) enum SmallState {
    Loading {
        since: Instant,
    },
    /// The list shows the coloured tile instead (a custom emoji its name), without a
    /// word. May be fetched again from `retry_at` on (custom emoji only).
    Failed {
        retry_at: Instant,
    },
    /// Browser avatar whose downscale job hit queue overflow or decode timeout: shows the
    /// coloured tile until `retry_at`, then automatically requests again with exponential
    /// backoff. Once `tick()` wakes the frame for a due deadline it sets `retry_at = None`
    /// so an off-screen avatar never causes repeated idle redraws.
    RetryLater {
        retry_at: Option<Instant>,
    },
    Ready {
        pixels: Pixels,
        /// One for each size it is drawn at, the one drawn last at the end. A custom
        /// emoji has three at most (in a line, and big in two or three rows).
        encoded: Vec<Encoded>,
    },
    /// Browser-native avatar backed by header-checked compressed bytes in
    /// `avatar_bytes_by_id` (zero `DynamicImage` pixels in wasm memory).
    BrowserReady {
        id: u64,
    },
}

#[cfg(test)]
mod tests;
