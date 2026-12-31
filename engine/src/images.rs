//! Pictures: what the terminal can draw, how large a picture is on screen, decoding,
//! and the cache of decoded and encoded pictures. The UI thread owns the cache; the
//! Matrix worker only fetches and decodes.
//!
//! With the kitty protocol a picture is sent to the terminal once and then shown through
//! ordinary cells (Unicode placeholders), so scrolling, cropping and popups on top work
//! like for text. Everywhere else pictures are drawn with coloured half blocks.
//!
//! The types that all parts share are here.
//!
//! | File | What is in it |
//! |---|---|
//! | **What can be drawn, and how large** | |
//! | `detect.rs` | asking the terminal what it can draw |
//! | `cells.rs` | the size of a picture on the screen, in cells |
//! | `limits.rs` | how large a picture may be: to be fetched, to be decoded |
//! | `file_size.rs` | the size of a file in words |
//! | **From a file to pixels** | |
//! | `header.rs`, `jpeg.rs`, `exif.rs` | what a file says of itself, read before it is decoded |
//! | `decode.rs` | decoding within the limits |
//! | `animation.rs` | the frames of a picture that moves |
//! | `blurhash.rs` | the blurred preview of a picture that is not there yet |
//! | `demo.rs` | the pictures of the demo, made in code |
//! | **To the screen** | |
//! | `store.rs` | the cache, with what the terminal is sent (ratatui-image's encodings, made on a thread of their own for the viewer) |
//! | `halfblocks.rs` | pictures of coloured half blocks |
//! | `kitty_cells.rs` | the cells that show a picture the terminal has |
//! | **Tests and measuring only** | |
//! | `kitty_model.rs`, `testing.rs`, `bench.rs` | a terminal that keeps pictures, made-up files, how long drawing takes |

// The bytes come from a file of someone else's: they are read with `get` and the like,
// and an index or slice that cannot fail says why.
#![cfg_attr(not(test), warn(clippy::indexing_slicing))]

pub mod animation;
#[cfg(feature = "bench-pictures")]
pub mod bench;
mod blurhash;
mod cells;
mod decode;
pub(crate) mod demo;
#[cfg(not(target_family = "wasm"))]
mod detect;
mod exif;
mod file_size;
pub(crate) mod halfblocks;
mod header;
mod jpeg;
pub(crate) mod kitty_cells;
#[cfg(test)]
pub(crate) mod kitty_model;
mod limits;
mod store;
#[cfg(test)]
pub mod testing;

use std::sync::Arc;

use image::DynamicImage;

use crate::model::MediaRef;

#[cfg(not(target_family = "wasm"))]
pub use animation::prepare as prepare_animation;
pub use animation::{Animation, BrowserAnim, BrowserAnimError, Job, Refused};
pub use blurhash::BlurHash;
pub use cells::{EMOTE_CELLS, MAX_COLS, MAX_ROWS, fit_cells, inline_limit, rows_covered};
use cells::{STICKER_MAX_CELLS, UNKNOWN_CELLS};
#[cfg(any(not(target_family = "wasm"), test, feature = "bench-pictures"))]
pub use decode::decode;
#[cfg(any(test, feature = "fuzzing"))]
pub use decode::decode_avatar;
#[cfg(any(not(target_family = "wasm"), test))]
pub use decode::decode_avatar_within;
pub(crate) use decode::decode_pixels;
#[cfg(any(test, feature = "bench-pictures", feature = "fuzzing"))]
pub use decode::decode_with_limits;
#[cfg(not(target_family = "wasm"))]
pub use decode::decode_within;
pub use demo::demo_animation_pixels;
#[cfg(any(test, all(feature = "worker-scenarios", target_family = "wasm")))]
pub use demo::demo_picture;
#[cfg(not(target_family = "wasm"))]
pub(crate) use detect::{in_multiplexer, placeholders_broken};
pub(crate) use exif::tiff_orientation;
pub use file_size::{human_size, human_size_down, human_size_up};
#[cfg(any(target_family = "wasm", test, feature = "fuzzing"))]
pub use header::check_browser_avatar_header;
pub use header::{BrowserImageHeader, check_browser_bitmap_header, is_animated_png};
pub(crate) use jpeg::jpeg_header;
pub use limits::{
    AVATAR_PIXELS, BROWSER_FULL_PIXELS, BROWSER_MAX_DECODE_SIDE, BROWSER_THUMBNAIL_PIXELS,
    DecodeLimits, EMOTE_IN_FLIGHT, EMOTE_PIXELS, FULL_PIXELS, MAX_DECODE_ALLOC, MAX_DECODE_SIDE,
    MAX_DOWNLOAD, THUMBNAIL_PIXELS, browser_bitmap_target, browser_skip_download_reason,
    fit_within,
};
#[cfg(target_family = "wasm")]
pub use store::SlicedProtocol;
#[cfg(not(target_family = "wasm"))]
pub use store::{ANIMATIONS_AT_ONCE, ANIMATIONS_MOST, EncodeDone, NATIVE_ENCODE_PER_FRAME};
pub use store::{
    AvatarKind, AvatarPlacement, AvatarScaleError, BROWSER_ENCODE_PER_FRAME, Encoded, ImageStore,
    MotionBadge, PictureKind, PicturePlacement, ViewerContent,
};
pub(crate) use store::{BrowserAvatarGuard, SavedAvatarCell};

pub type Pixels = Arc<DynamicImage>;

/// A decoded picture, scaled down to what is useful on a screen.
#[derive(Clone)]
pub struct Decoded {
    pub pixels: Pixels,
    /// Pixel size of the file before scaling down.
    pub original: (u32, u32),
    /// The file is of a kind that can have more than one frame (see [`animation`]).
    pub moves: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    Kitty {
        /// The terminal accepts compressed transmissions.
        compress: bool,
        /// Pictures can have frames, and play by themselves.
        animate: bool,
    },
    Halfblocks,
}

/// How pictures get onto this terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Graphics {
    /// `None`: pictures are off.
    pub protocol: Option<Protocol>,
    /// Size of one cell in pixels. A guess with the right proportions for half blocks.
    pub font: (u16, u16),
}

const NOMINAL_FONT: (u16, u16) = (10, 20);

/// Why a picture is not shown whose file says of itself that it is one, and is not whole or not
/// right. The worker does not keep such a file (`matrix::media::source`).
pub(crate) const DAMAGED: &str = "the file is damaged";

impl Graphics {
    pub fn off() -> Self {
        Self {
            protocol: None,
            font: NOMINAL_FONT,
        }
    }

    pub fn halfblocks() -> Self {
        Self {
            protocol: Some(Protocol::Halfblocks),
            font: NOMINAL_FONT,
        }
    }

    /// Whether animated pictures can play here.
    pub fn animates(&self) -> bool {
        matches!(self.protocol, Some(Protocol::Kitty { animate: true, .. }))
    }
}

/// A picture the worker should fetch.
pub struct Request {
    pub key: String,
    pub media: Box<MediaRef>,
    /// File size as stated by the sender.
    pub size: Option<u64>,
    /// The whole file for the viewer, not a small version.
    pub full: bool,
    /// Dynamic device-pixel target for browser server-thumbnail requests and
    /// `createImageBitmap` resizing (`None` outside the browser).
    pub max_pixels: Option<(u32, u32)>,
}

/// How a picture message is laid out in the timeline.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub enum Slot {
    /// Pictures are off: the message shows its text instead.
    Off,
    /// One line saying why there is no picture.
    Failed(String),
    /// Columns and rows kept free for the picture.
    Cells(u16, u16),
}

/// Outside tests: why a picture failed can be an error's own words.
#[cfg(not(test))]
impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Off"),
            Self::Failed(_) => f.write_str("Failed"),
            Self::Cells(columns, rows) => write!(f, "Cells({columns}, {rows})"),
        }
    }
}

#[cfg(test)]
mod tests;
