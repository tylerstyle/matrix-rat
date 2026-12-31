//! The pictures of messages are decoded by the browser itself (`createImageBitmap`), and made
//! smaller while that is done. This keeps the pixels of large photos out of the app's own memory,
//! which never shrinks: the page holds an `ImageBitmap` for each picture under a number, and closes
//! it when the picture is let go of. Avatars and custom emoji that are large or move are made small
//! in the same way.
//!
//! Old versions of Safari (before 17) cannot make a picture smaller while they decode it. There it
//! is decoded whole, one at a time and only up to a size, and drawn smaller on a canvas.
//!
//! | File | Holds |
//! |---|---|
//! | `bitmaps/sizes.rs` | how large a picture is decoded, and whether the browser did as it was told |
//! | `bitmaps/queue.rs` | the pictures of messages that wait to be decoded |
//! | `bitmaps/avatars.rs` | avatars and custom emoji that wait to be made small |
//! | `bitmaps/animations.rs` | how many moving pictures are kept, and which goes first |
//! | `bitmaps/fallback.rs` | the way of old Safari: one at a time, and no longer than so long |
//! | `bitmaps/decode_dom.rs` | the decoding itself, in the page |
//! | `bitmaps/store_dom.rs` | the decoded pictures, in the page |
//!
//! The two files that end in `_dom` touch the page and are built for the browser only. The others
//! are rules, which are tested natively, too. In here is why a decoding fails, and how long it may
//! take.

mod animations;
#[cfg(any(target_family = "wasm", test))]
mod avatars;
#[cfg(target_family = "wasm")]
mod decode_dom;
#[cfg(any(target_family = "wasm", test))]
mod fallback;
#[cfg(any(target_family = "wasm", test))]
mod queue;
mod sizes;
#[cfg(target_family = "wasm")]
mod store_dom;

use std::time::Duration;

#[cfg(any(target_family = "wasm", test))]
pub(crate) use animations::AnimBlobCache;
#[cfg(target_family = "wasm")]
use animations::AnimInsertOutcome;
pub use animations::{
    BROWSER_ANIM_FILE_LIMIT_DESKTOP, BROWSER_ANIM_FILE_LIMIT_TOUCH, MAX_ANIM_BLOBS_DESKTOP,
    MAX_ANIM_BLOBS_TOUCH, MAX_ANIM_BYTES_DESKTOP, MAX_ANIM_BYTES_TOUCH, anim_cache_limits,
    browser_anim_file_limit,
};
#[cfg(target_family = "wasm")]
pub(crate) use avatars::{
    AvatarDownscaleQueue, enqueue_avatar_job, run_avatar_downscale_with_deadline,
};
#[cfg(target_family = "wasm")]
pub(crate) use decode_dom::{
    await_image_bitmap_opt, decode_bitmap_keeping_blob, decode_blob_bitmap, downscale_avatar_blob,
    make_blob, resize_supported,
};
#[cfg(target_family = "wasm")]
use fallback::BitmapReceiver;
#[cfg(target_family = "wasm")]
pub(crate) use queue::{DecodeJob, DecodeQueue};
pub use sizes::{
    PROBE_PNG_4X4, ResizeAxis, UNRESIZED_FALLBACK_MAX_PIXELS, can_decode_unresized_fallback,
    fit_dimensions, handle_options_decode_outcome, needs_rescale, options_resize_was_ignored,
    rescale_size, single_axis_resize,
};
#[cfg(target_family = "wasm")]
pub(crate) use store_dom::BitmapStore;

/// Timeout bounding a single `createImageBitmap` decode or canvas-rescale step so a hung
/// browser promise cannot hold `FallbackGate` or `AvatarDownscaleQueue` for the rest
/// of the session (`L1`, `images N2`).
pub const FALLBACK_DECODE_TIMEOUT: Duration = Duration::from_secs(20);

/// Overall per-job timeout around one `OsRequest::DownscaleAvatar` decode + canvas encode
/// so a hung browser decode never stalls subsequent avatars (`images N2`).
pub const AVATAR_DOWNSCALE_TIMEOUT: Duration = Duration::from_secs(20);

/// Typed error returned by `decode_blob_bitmap` so callers classify timeouts and
/// transient canvas failures without matching error strings.
#[cfg(any(target_family = "wasm", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecodeBlobError {
    TimedOut,
    TransientCanvas,
    TooLarge,
    Damaged,
    Failed,
}

#[cfg(any(target_family = "wasm", test))]
impl DecodeBlobError {
    #[cfg(target_family = "wasm")]
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::TimedOut => "took too long to load",
            Self::TransientCanvas | Self::Failed => "could not be loaded",
            Self::TooLarge => "too large to display in this browser",
            Self::Damaged => "the file is damaged",
        }
    }

    pub(crate) fn into_avatar_scale_error(self) -> matrix_rat_engine::engine::AvatarScaleError {
        use matrix_rat_engine::engine::AvatarScaleError;
        match self {
            Self::TimedOut => AvatarScaleError::TimedOut,
            Self::TransientCanvas => AvatarScaleError::RetryLater,
            Self::TooLarge | Self::Damaged | Self::Failed => AvatarScaleError::Failed,
        }
    }
}
