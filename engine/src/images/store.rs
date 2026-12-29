//! The cache of pictures: decoded pixels, and what the terminal is sent for them at
//! each size (ratatui-image's kitty and half-block encodings); the viewer's encodings
//! are made on a thread of their own.

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[cfg(not(target_family = "wasm"))]
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};
use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;
#[cfg(not(target_family = "wasm"))]
use ratatui::layout::Size;
use ratatui::style::{Color, Modifier};
#[cfg(not(target_family = "wasm"))]
use ratatui_image::protocol::halfblocks::Halfblocks;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::protocol::kitty::Kitty;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::sliced::SlicedProtocol;
#[cfg(not(target_family = "wasm"))]
use ratatui_image::{FontSize, Resize};
#[cfg(any(not(target_family = "wasm"), test))]
use tokio::sync::mpsc::UnboundedSender;

#[cfg(test)]
use super::BROWSER_FULL_PIXELS;
use super::blurhash::Previews;
use super::demo::demo_still;
use super::halfblocks::HalfblockGrid;
use super::kitty_cells::KittyCells;
use super::{
    BROWSER_MAX_DECODE_SIDE, BROWSER_THUMBNAIL_PIXELS, BlurHash, DecodeLimits, Decoded,
    EMOTE_IN_FLIGHT, Graphics, MAX_COLS, MAX_ROWS, Pixels, Protocol, Request, STICKER_MAX_CELLS,
    Slot, THUMBNAIL_PIXELS, UNKNOWN_CELLS, browser_bitmap_target, browser_skip_download_reason,
    fit_cells, inline_limit,
};
use crate::app::OsRequest;
use crate::model::{ImageInfo, ImageSource};
use crate::platform::Platform;
use crate::time::Instant;

/// Memory the cache may hold before the pictures unused for longest are dropped.
/// Smaller in the browser (`16 MiB`) to stay friendly to mobile memory limits.
const BROWSER_CACHE_BYTES: usize = 16 * 1024 * 1024;
#[cfg(not(target_family = "wasm"))]
const CACHE_BYTES: usize = 64 * 1024 * 1024;
#[cfg(target_family = "wasm")]
const CACHE_BYTES: usize = BROWSER_CACHE_BYTES;
const CACHE_ENTRIES: usize = 256;
/// Maximum newly-encoded inline pictures per draw frame on the browser's single thread.
/// Already-cached encodings do not count against this budget; remaining pictures stay as
/// placeholders for one frame and fill in on the next animation frame.
pub const BROWSER_ENCODE_PER_FRAME: usize = 2;
/// Maximum newly-encoded inline pictures per draw frame in the interactive terminal, so
/// scrolling or opening a media-heavy room stays responsive instead of blocking one frame.
#[cfg(not(target_family = "wasm"))]
pub const NATIVE_ENCODE_PER_FRAME: usize = 4;
/// Room pictures kept natively; at 96x96 each that is some 20 MB at the very most. On
/// top of that each keeps, for each size it is drawn at, what the terminal is sent:
/// kitty's base64 of the pixels of those cells, which is a third more than their four
/// bytes each. That is at most [`AVATAR_SIZES`] for each, so 512 x 3 in all; with cells
/// of 10 by 20 pixels, some 2 KB for two cells and 9 KB for four by two, some 6 MB for
/// all 512 at both. It grows with the pixels of a cell.
const AVATAR_ENTRIES: usize = 512;
/// Tighter room/user picture cache cap on the browser, matching the browser `blob:` URL
/// LRU cap (`MAX_CACHED_URLS = 128`) and holding only tiny compressed bytes.
const BROWSER_AVATAR_ENTRIES: usize = 128;
/// Total compressed-byte budget for browser avatars held in wasm memory (`avatar_bytes_by_id`),
/// evicted LRU alongside [`BROWSER_AVATAR_ENTRIES`] so bloated or spam avatars cannot grow
/// wasm linear memory unboundedly.
const BROWSER_AVATAR_BYTES: usize = 4 * 1024 * 1024;
/// Compressed byte threshold above which a browser avatar is re-encoded to a compact `<= 96×96`
/// static PNG via `OsRequest::DownscaleAvatar` instead of keeping padded original bytes in
/// wasm and `blob:` caches.
const AVATAR_REENCODE_BYTES: usize = 64 * 1024;
/// Largest avatar dimension handed directly to browser `<img src="blob:...">` without
/// asynchronous `createImageBitmap` downscaling. Server thumbnails are `96×96`; larger
/// un-thumbnailed fallbacks rescale to `96×96` off wasm linear memory first.
const AVATAR_DIRECT_MAX_SIDE: u32 = 512;
/// Sizes a room picture is kept made for at once: it is drawn at two (see
/// [`ImageStore::avatar`]), and one more is spare. Frames that draw it at more sizes
/// keep them all, until two frames in a row draw fewer.
const AVATAR_SIZES: usize = 3;
/// Custom emoji pictures kept natively, and the memory they may take together with what
/// was made of them for the terminal: 128 of the largest (128x128), or all 256 of the
/// usual smaller ones. Those on screen always stay.
const EMOTE_ENTRIES: usize = 256;
const EMOTE_BYTES: usize = 8 * 1024 * 1024;
/// Compressed-byte budget for browser custom emoji held in wasm memory (`emote_bytes_by_id`).
const BROWSER_EMOTE_ENTRIES: usize = 256;
const BROWSER_EMOTE_BYTES: usize = 16 * 1024 * 1024;
/// Sizes remembered for pictures whose message did not state one.
const LEARNED_ENTRIES: usize = 4096;
/// A request the worker never answered (it restarted) may be made again after this.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
/// A custom emoji picture that failed is fetched again, when it is drawn again, after
/// this long; each failure in a row doubles it, up to [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Initial cooldown before retrying a browser `<canvas>` avatar whose DOM creation failed,
/// doubling on consecutive failures up to [`BROWSER_AVATAR_RETRY_MAX`] and resetting on
/// success so persistent failures never blink the tile every second.
const BROWSER_AVATAR_RETRY_FIRST: Duration = Duration::from_secs(1);
const BROWSER_AVATAR_RETRY_MAX: Duration = Duration::from_secs(60);
/// Above this many pixels a kitty transmission is compressed (`o=z`), if the terminal
/// supports it. Covers inline photos (typically ~50k-100k px) over SSH while leaving tiny
/// 1-2 cell avatars/emotes uncompressed where zlib overhead is not worth it.
#[cfg(any(not(target_family = "wasm"), test))]
pub(super) const COMPRESS_ABOVE: u32 = 16 * 1024;

mod playing;

pub use playing::MotionBadge;
use playing::Playing;
#[cfg(not(target_family = "wasm"))]
pub use playing::{AT_ONCE as ANIMATIONS_AT_ONCE, MOST as ANIMATIONS_MOST};

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// What the browser draws for a picture: half-block cells (`▀`/`▄`/` ` with fg/bg RGB
/// colours), cached per picture and cell size.
#[cfg(target_family = "wasm")]
pub enum SlicedProtocol {
    Halfblocks(HalfblockGrid),
}

/// A picture turned into what the terminal draws, for one size in cells.
pub struct Encoded {
    pub size: (u16, u16),
    pub protocol: SlicedProtocol,
    /// The id the terminal knows the picture by (kitty only).
    pub kitty_id: Option<u32>,
    /// The terminal has received it. Until then the picture travels inside the first
    /// cell it is drawn into, and is lost if something else is drawn over that cell.
    pub shown: bool,
    bytes: usize,
    /// The frame it was last drawn in. A room picture keeps one for each size it is
    /// drawn at; one drawn in the current frame or the one before stays.
    drawn: u64,
}

/// The pixels that `size` cells cover.
#[cfg(not(target_family = "wasm"))]
pub(super) fn pixels_of_cells(size: (u16, u16), font: (u16, u16)) -> (u32, u32) {
    let pixels = |cells: u16, cell: u16| u32::from(cells) * u32::from(cell);
    (pixels(size.0, font.0), pixels(size.1, font.1))
}

/// `picture` scaled to fit into `pixels`, and padded with transparency to be exactly as
/// large.
#[cfg(not(target_family = "wasm"))]
pub(super) fn fit_to_pixels(picture: &DynamicImage, pixels: (u32, u32)) -> DynamicImage {
    let side = |pixels: u32| u16::try_from(pixels).unwrap_or(u16::MAX);
    Resize::Fit(Some(FilterType::Triangle)).resize(
        picture,
        FontSize::new(1, 1),
        Size::new(side(pixels.0), side(pixels.1)),
        None,
    )
}

/// What kitty's protocol sends for a picture that has the shape of its cells (see
/// [`fit_to_pixels`]): their pixels, or fewer, for the terminal to scale up.
#[cfg(not(target_family = "wasm"))]
pub(super) fn encode_fitted(
    fitted: DynamicImage,
    size: (u16, u16),
    kitty_id: u32,
    compress: bool,
) -> Option<Encoded> {
    let compress = compress && fitted.width() * fitted.height() > COMPRESS_ABOVE;
    let bytes = fitted.as_bytes().len() / 3 * 4;
    let cells = Size::new(size.0, size.1);
    let kitty = Kitty::new(fitted, cells, kitty_id, false, compress, false).ok()?;
    Some(Encoded {
        size,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// Turns pixels into what the terminal draws. `None` if pictures are off or the
/// encoding failed.
#[cfg(not(target_family = "wasm"))]
fn encode(
    pixels: &DynamicImage,
    size: (u16, u16),
    graphics: Graphics,
    kitty_id: u32,
) -> Option<Encoded> {
    match graphics.protocol? {
        Protocol::Kitty { compress, .. } => {
            let fitted = fit_to_pixels(pixels, pixels_of_cells(size, graphics.font));
            encode_fitted(fitted, size, kitty_id, compress)
        }
        Protocol::Halfblocks => {
            let halfblocks = Halfblocks::new(pixels.clone(), Size::new(size.0, size.1)).ok()?;
            Some(Encoded {
                size,
                protocol: SlicedProtocol::Halfblocks(halfblocks),
                kitty_id: None,
                // Half blocks are plain cells; there is nothing to transmit.
                shown: true,
                bytes: usize::from(size.0) * usize::from(size.1) * 16,
                drawn: 0,
            })
        }
    }
}

/// A room picture for `cells`, whichever size it is drawn at: cut to the shape of
/// those cells around its middle, so that it fills them without being squeezed.
/// `None` if pictures are not sent to the terminal, or for no cells at all.
#[cfg(not(target_family = "wasm"))]
fn encode_avatar(
    pixels: &DynamicImage,
    graphics: Graphics,
    kitty_id: u32,
    cells: (u16, u16),
) -> Option<Encoded> {
    let Some(Protocol::Kitty { .. }) = graphics.protocol else {
        return None;
    };
    let (cols, rows) = cells;
    if cols == 0 || rows == 0 {
        return None;
    }
    let width = u32::from(cols) * u32::from(graphics.font.0.max(1));
    let height = u32::from(rows) * u32::from(graphics.font.1.max(1));
    let (crop_width, crop_height) = cover_crop((pixels.width(), pixels.height()), (width, height));
    let fitted = pixels
        .crop_imm(
            (pixels.width() - crop_width) / 2,
            (pixels.height() - crop_height) / 2,
            crop_width,
            crop_height,
        )
        .resize_exact(width, height, FilterType::Triangle);
    let bytes = fitted.as_bytes().len() / 3 * 4;
    let kitty = Kitty::new(fitted, Size::new(cols, rows), kitty_id, false, false, false).ok()?;
    Some(Encoded {
        size: cells,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// The largest part of a picture of `source` pixels that has the shape of `target`.
#[cfg(any(not(target_family = "wasm"), test))]
fn cover_crop(source: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(source.0.max(1)), u64::from(source.1.max(1)));
    let (target_width, target_height) = (u64::from(target.0.max(1)), u64::from(target.1.max(1)));
    if width * target_height > height * target_width {
        // Too wide: full height, part of the width.
        (
            ((height * target_width / target_height).max(1)) as u32,
            height as u32,
        )
    } else {
        (
            width as u32,
            ((width * target_height / target_width).max(1)) as u32,
        )
    }
}

/// A custom emoji for its cells: scaled to fit them, proportions kept, in the middle of
/// a transparent box of exactly their size. Nothing is cut off: a wide emoji is still
/// the whole emoji.
#[cfg(not(target_family = "wasm"))]
fn encode_emote(
    pixels: &DynamicImage,
    graphics: Graphics,
    kitty_id: u32,
    cells: (u16, u16),
) -> Option<Encoded> {
    let Some(Protocol::Kitty { .. }) = graphics.protocol else {
        return None;
    };
    let (cols, rows) = cells;
    let width = u32::from(cols.max(1)) * u32::from(graphics.font.0.max(1));
    let height = u32::from(rows.max(1)) * u32::from(graphics.font.1.max(1));
    let scaled = pixels
        .resize(width, height, FilterType::Triangle)
        .into_rgba8();
    let mut canvas = RgbaImage::new(width, height);
    image::imageops::overlay(
        &mut canvas,
        &scaled,
        i64::from(width.saturating_sub(scaled.width()) / 2),
        i64::from(height.saturating_sub(scaled.height()) / 2),
    );
    let fitted = DynamicImage::ImageRgba8(canvas);
    let bytes = fitted.as_bytes().len();
    let kitty = Kitty::new(fitted, Size::new(cols, rows), kitty_id, false, false, false).ok()?;
    Some(Encoded {
        size: cells,
        protocol: SlicedProtocol::Kitty(kitty),
        kitty_id: Some(kitty_id),
        shown: false,
        bytes,
        drawn: 0,
    })
}

/// Turns pixels into cached half-block cells in the browser. Terminal-only graphics
/// protocols (kitty) are never used there.
#[cfg(target_family = "wasm")]
fn encode(
    pixels: &DynamicImage,
    size: (u16, u16),
    graphics: Graphics,
    _kitty_id: u32,
) -> Option<Encoded> {
    match graphics.protocol? {
        Protocol::Halfblocks => {
            let grid = HalfblockGrid::encode(pixels, size)?;
            let bytes = grid.bytes();
            Some(Encoded {
                size,
                protocol: SlicedProtocol::Halfblocks(grid),
                kitty_id: None,
                // Half blocks are plain cells; there is nothing to transmit.
                shown: true,
                bytes,
                drawn: 0,
            })
        }
        Protocol::Kitty { .. } => None,
    }
}

#[cfg(target_family = "wasm")]
fn encode_avatar(
    _pixels: &DynamicImage,
    _graphics: Graphics,
    _kitty_id: u32,
    _cells: (u16, u16),
) -> Option<Encoded> {
    None
}

#[cfg(target_family = "wasm")]
fn encode_emote(
    _pixels: &DynamicImage,
    _graphics: Graphics,
    _kitty_id: u32,
    _cells: (u16, u16),
) -> Option<Encoded> {
    None
}

enum State {
    Loading {
        since: Instant,
    },
    Failed(String),
    Ready {
        pixels: Option<Pixels>,
        encoded: Option<Encoded>,
        bitmap_id: Option<u64>,
        bitmap_size: Option<(u32, u32)>,
        sample_requested: bool,
    },
}

struct Entry {
    state: State,
    /// The frame this picture was last drawn or asked for in.
    used: u64,
}

impl Entry {
    fn bytes(&self) -> usize {
        match &self.state {
            State::Ready {
                pixels,
                encoded,
                bitmap_size,
                ..
            } => {
                let px_bytes = pixels.as_ref().map_or(0, |p| p.as_bytes().len());
                let enc_bytes = encoded.as_ref().map_or(0, |e| e.bytes);
                let bmp_bytes = bitmap_size.map_or(0, |(w, h)| {
                    (w as usize).saturating_mul(h as usize).saturating_mul(4)
                });
                px_bytes + enc_bytes + bmp_bytes
            }
            State::Loading { .. } | State::Failed(_) => 0,
        }
    }
}

enum ViewerState {
    Loading,
    Failed(String),
    Ready {
        pixels: Option<Pixels>,
        bitmap_id: Option<u64>,
        bitmap_size: Option<(u32, u32)>,
        sample_requested: bool,
    },
}

struct PendingBrowserDecode {
    key: String,
    full: bool,
    original: (u32, u32),
    anim_id: Option<u64>,
}

/// The full-window view of one picture.
pub struct Viewer {
    pub info: ImageInfo,
    state: ViewerState,
    /// Pixel size of the file, once known.
    pub original: Option<(u32, u32)>,
    encoded: Option<Encoded>,
    /// The size an encoding is under way for on another thread.
    encoding: Option<(u16, u16)>,
    /// That encoding is to be thrown away when it arrives.
    encoding_stale: bool,
}

/// What the viewer has to show right now.
pub enum ViewerContent<'a> {
    Loading,
    /// The picture is being prepared for this window size.
    Preparing,
    Failed(&'a str),
    Ready(&'a mut Encoded),
}

/// A viewer encoding (or a demo's animation) finished on another thread. The terminal's
/// alone: the browser has no thread to encode on (`App::start_images` is the terminal's).
#[cfg(any(not(target_family = "wasm"), test))]
pub enum EncodeDone {
    Viewer {
        key: String,
        size: (u16, u16),
        encoded: Option<Encoded>,
    },
    /// The frames of one of the demo's pictures: others come from the worker.
    Animation {
        key: String,
        viewer: bool,
        job: super::Job,
        result: Result<Box<super::Animation>, super::Refused>,
    },
}

/// Which picture a pending transmission belongs to.
enum Target {
    Inline(String),
    Viewer,
    Avatar(String, (u16, u16)),
    Emote(String, (u16, u16)),
}

/// A small picture by its `mxc://` address: a room's or a person's picture, or a
/// custom emoji.
struct Small {
    state: SmallState,
    /// The frame it was last drawn in.
    used: u64,
    /// How many fetches failed in a row.
    failures: u32,
    /// How many browser downscale decode timeouts happened for this avatar in this session.
    timeouts: u32,
}

impl Small {
    /// The fetch failed: the picture is not asked for again before [`retry_wait`].
    fn fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
        self.state = SmallState::Failed {
            retry_at: Instant::now() + retry_wait(self.failures),
        };
    }

    /// The memory its pixels take, and what was made of them for the terminal.
    fn bytes(&self) -> usize {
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
    fn on_its_way(&self) -> bool {
        matches!(self.state, SmallState::Loading { since } if since.elapsed() < REQUEST_TIMEOUT)
    }
}

/// The pause after the `failures`th failure in a row: [`RETRY_FIRST`], doubling.
fn retry_wait(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(RETRY_MAX)
}

/// The pause after the `failures`th consecutive browser avatar DOM failure:
/// [`BROWSER_AVATAR_RETRY_FIRST`] (1 s), doubling up to [`BROWSER_AVATAR_RETRY_MAX`] (60 s).
fn browser_avatar_retry_wait(failures: u32) -> Duration {
    BROWSER_AVATAR_RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(BROWSER_AVATAR_RETRY_MAX)
}

/// Per-avatar retry state for browser `<canvas>` creation failures.
#[derive(Default, Debug, Clone, Copy)]
struct BrowserAvatarRetry {
    failures: u32,
    retry_at: Option<Instant>,
}

/// Shape of an avatar picture in the browser overlay: users are circular, rooms and
/// spaces are rounded squares, and custom emoji stay square with `object-fit: contain`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AvatarKind {
    User,
    Room,
    Emote,
}

impl AvatarKind {
    /// `User` for direct chats (`m.direct` or `RoomKind::Person`), `Room` otherwise.
    pub const fn from_direct(direct: bool) -> Self {
        if direct { Self::User } else { Self::Room }
    }
}

/// Kind of real picture placement in the browser `<canvas>` overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PictureKind {
    Inline { play_mark: bool },
    Viewer,
}

/// One message or viewer picture placed over ratatui cells during the current browser
/// frame. Identifies the decoded `ImageBitmap` in the shell's `BitmapStore` by an
/// opaque monotonic `id` (never an `mxc://` URI or event id).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PicturePlacement {
    /// Opaque monotonic bitmap id stored in the shell's `BitmapStore` (never an mxc:// or event id).
    pub id: u64,
    /// Stable per-key animation id stored in the shell's `AnimBlobCache` (independent of
    /// the still bitmap `id` so bitmap eviction/re-decode and viewer reuse share one blob).
    pub anim_id: Option<u64>,
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
    pub skip: u16,
    pub total_rows: u16,
    pub kind: PictureKind,
    /// The picture moves, and is to play here: off, it is shown still. Set only once the
    /// shell says that it can play pictures ([`ImageStore::set_browser_animations`]).
    pub plays: bool,
    /// Show the `" GIF "` badge on the still `<canvas>` (unclicked / reduced motion /
    /// over byte cap / bridged `fi.mau.gif` video thumbnail).
    pub gif_badge: bool,
}

#[cfg(test)]
impl PicturePlacement {
    /// The visible cell rectangle as a ratatui [`Rect`].
    pub(crate) const fn rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

/// Measured browser cell dimensions, device pixel ratio, and viewport CSS size.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BrowserMetrics {
    cell_w: f32,
    cell_h: f32,
    dpr: f64,
    viewport_px: (f64, f64),
}

/// One avatar picture placed over ratatui cells during the current browser frame.
/// Identifies the decoded picture by an opaque numeric `id` (never a `mxc://` URI).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AvatarPlacement {
    /// Opaque monotonic identifier for the cached avatar entry; changes if evicted and
    /// fetched again.
    pub id: u64,
    /// Leftmost column of the visible cell rectangle on the grid.
    pub x: u16,
    /// Topmost row of the visible cell rectangle on the grid.
    pub y: u16,
    /// Width of the visible cell rectangle in columns.
    pub width: u16,
    /// Height of the visible cell rectangle in rows.
    pub height: u16,
    /// Rows of the whole avatar scrolled out above `y` (0 unless vertically clipped).
    pub skip: u16,
    /// Height of the whole unclipped avatar in cells (1 for 2×1 tiles, 2 for 4×2 tiles).
    pub total_rows: u16,
    /// User (circular) vs room/space (rounded square).
    pub kind: AvatarKind,
}

#[cfg(test)]
impl AvatarPlacement {
    /// The visible cell rectangle as a ratatui [`Rect`].
    pub(crate) const fn rect(self) -> Rect {
        Rect::new(self.x, self.y, self.width, self.height)
    }
}

/// One cell cleared for a browser avatar placement, paired with the pre-clear tile cell
/// and the cleared sentinel appearance so occlusion and end-of-frame verification restore
/// only cells that still hold the cleared sentinel (never overwriting later draws).
pub(crate) struct SavedAvatarCell {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) saved: Cell,
    pub(crate) expected_fg: Color,
    pub(crate) expected_bg: Color,
    pub(crate) expected_modifier: Modifier,
}

/// Pre-clear tile cells and expected cleared cell appearance for one placed browser
/// avatar in the current frame: lets occlusion restore initial tiles and end-of-frame
/// verification drop placements overwritten by later overlays.
#[derive(Default)]
pub(crate) struct BrowserAvatarGuard {
    pub(crate) cells: Vec<SavedAvatarCell>,
}

/// Compressed avatar payload kept for browser `<img>` `blob:` URL creation (no RGBA
/// pixel decode or PNG re-encode in wasm).
struct BrowserAvatar {
    bytes: Vec<u8>,
    mime: &'static str,
}

/// Whether a header-checked browser avatar must be re-encoded through
/// `OsRequest::DownscaleAvatar` into a compact `<= 96×96` static PNG before caching:
/// - dimensions exceed [`AVATAR_DIRECT_MAX_SIDE`] (`512 px`),
/// - compressed bytes exceed [`AVATAR_REENCODE_BYTES`] (`64 KiB`, e.g. padded 1×1 PNG), or
/// - format can animate (`image/gif`, `image/webp`, or APNG with an `acTL` chunk), keeping
///   avatars still (first frame) so they do not burn phone CPU/battery.
fn needs_browser_avatar_reencode(bytes: &[u8], mime: &str, original: (u32, u32)) -> bool {
    original.0 > AVATAR_DIRECT_MAX_SIDE
        || original.1 > AVATAR_DIRECT_MAX_SIDE
        || bytes.len() > AVATAR_REENCODE_BYTES
        || matches!(mime, "image/gif" | "image/webp")
        || (mime == "image/png" && super::is_animated_png(bytes))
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
const AVATAR_TIMEOUT_RETRIES_MAX: u32 = 3;

/// Retry pause for an inline picture whose download hit [`crate::matrix::BUSY_DOWNLOAD`].
const BUSY_PICTURE_RETRY_DELAY: Duration = Duration::from_secs(10);

enum SmallState {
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

pub struct ImageStore {
    pub graphics: Graphics,
    entries: HashMap<String, Entry>,
    /// Sizes found by decoding, for pictures whose message did not state one. Kept even
    /// when the picture leaves the cache, so the layout never flips back.
    learned: HashMap<String, (u32, u32)>,
    requests: Vec<Request>,
    /// Counts frames, to know what was used recently.
    frame: u64,
    /// Changes whenever the space a picture takes in the timeline may have changed.
    pub layout_rev: u64,
    pub viewer: Option<Viewer>,
    /// Monotonic counter incremented each time the viewer opens or switches entries so
    /// the browser resets zoom/pan immediately (even while the next image is loading).
    viewer_seq: u64,
    spinner: usize,
    /// A loading indicator was drawn in the current frame.
    animating: bool,
    /// Transmissions put into the current frame: where their first cell is.
    unverified: Vec<(Target, u16, u16)>,
    /// The kitty pictures drawn in this frame, for [`Self::name_parts`].
    kitty_cells: Vec<KittyCells>,
    /// Ids of pictures the terminal still holds but will not be asked to show again.
    garbage: Vec<u32>,
    next_id: u32,
    /// Where finished viewer encodings go. Without it they are done on the spot.
    #[cfg(any(not(target_family = "wasm"), test))]
    encoder: Option<UnboundedSender<EncodeDone>>,
    /// Room pictures by their `mxc://` address. They are tiny and have their own
    /// limit, apart from the pictures in messages.
    avatars: HashMap<String, Small>,
    avatar_requests: Vec<String>,
    /// Monotonic non-zero id assigned to each browser avatar placement.
    next_avatar_id: u64,
    /// Active compressed browser avatar bytes indexed by opaque `id`, cleared on eviction
    /// and [`ImageStore::clear`].
    avatar_bytes_by_id: HashMap<u64, BrowserAvatar>,
    /// Running byte total across [`Self::avatar_bytes_by_id`] for [`BROWSER_AVATAR_BYTES`].
    avatar_bytes_total: usize,
    /// In-flight browser `DownscaleAvatar` requests (`id -> mxc:// url`) for oversized,
    /// padded (`> AVATAR_REENCODE_BYTES`), or animated avatars.
    pending_avatar_rescales: HashMap<u64, String>,
    /// Browser avatar placements recorded during the current frame (empty on terminal).
    avatar_placements: Vec<AvatarPlacement>,
    /// Per-placement tile backup and expected cleared cells (1-to-1 with `avatar_placements`).
    avatar_guards: Vec<BrowserAvatarGuard>,
    /// Browser avatar retry backoff state after DOM `<canvas>` creation failures.
    avatar_retries: HashMap<u64, BrowserAvatarRetry>,
    /// Whether browser avatar placements are enabled when running on [`Platform::Browser`].
    browser_avatars_enabled: bool,
    /// Browser picture placements recorded during the current frame (empty on terminal).
    picture_placements: Vec<PicturePlacement>,
    /// Per-placement cell backup and expected cleared cells (1-to-1 with `picture_placements`).
    picture_guards: Vec<BrowserAvatarGuard>,
    /// Browser picture retry backoff state after DOM `<canvas>` creation failures.
    picture_retries: HashMap<u64, BrowserAvatarRetry>,
    /// Whether real `<canvas>` browser pictures are enabled when running on
    /// [`Platform::Browser`] (`false` when `images = "halfblocks"`).
    browser_pictures_enabled: bool,
    /// Measured browser cell size, DPR, and viewport size (`None` outside browser).
    browser_metrics: Option<BrowserMetrics>,
    /// Custom emoji pictures by their `mxc://` address, with a limit of their own.
    emotes: HashMap<String, Small>,
    emote_requests: Vec<String>,
    /// Active compressed browser custom emoji bytes indexed by opaque `id` (from the same
    /// monotonic generator as `avatar_bytes_by_id` so IDs never collide).
    emote_bytes_by_id: HashMap<u64, BrowserAvatar>,
    /// Running byte total across [`Self::emote_bytes_by_id`] for [`BROWSER_EMOTE_BYTES`].
    emote_bytes_total: usize,
    /// In-flight browser `DownscaleAvatar` requests (`id -> mxc:// url`) for oversized,
    /// padded (`> AVATAR_REENCODE_BYTES`), or animated custom emoji.
    pending_emote_rescales: HashMap<u64, String>,
    /// Changes when a custom emoji's picture arrives or goes: the lines it is in are
    /// laid out again, with two cells for it or with its name.
    pub emote_rev: u64,
    /// Cells where a custom emoji's data was painted over by something drawn later in
    /// the frame: no copy there carries it in the next frame (see
    /// [`ImageStore::verify`]).
    emotes_painted_over: Vec<(u16, u16)>,
    /// A custom emoji's data was painted over, or inline encoding hit its per-frame
    /// budget: the frame is drawn again.
    redraw: bool,
    /// Optional cap on newly encoded inline pictures per frame (`None` on the terminal;
    /// `Some(BROWSER_ENCODE_PER_FRAME)` in the browser).
    encode_budget: Option<usize>,
    /// Inline pictures encoded so far during the current frame.
    encoded_this_frame: usize,
    /// Where the app runs: enables browser-only pre-download size checks without altering
    /// native terminal behaviour.
    platform: Platform,
    /// Monotonic non-zero id for browser `createImageBitmap` decodes (`OsRequest::DecodeImage`).
    next_bitmap_id: u64,
    /// In-flight browser `DecodeImage` requests awaiting `on_browser_image_decoded`.
    pending_decodes: HashMap<u64, PendingBrowserDecode>,
    /// Browser bitmap IDs to `.close()` and drop via `OsRequest::ReleaseImages`.
    released_bitmaps: Vec<u64>,
    /// Per-picture retry deadlines for inline pictures that hit
    /// [`crate::matrix::BUSY_DOWNLOAD`]. `None` means the deadline already fired its
    /// one-shot redraw wake in `tick()` and awaits the next on-screen `request()`.
    busy_picture_retries: HashMap<String, Option<Instant>>,
    /// Queued browser bitmap `DecodeImage` / `SampleBitmapRgba` requests.
    bitmap_requests: Vec<OsRequest>,
    /// Blurred previews of pictures that are not there yet, those drawn last.
    previews: Previews,
    /// The pictures that move.
    playing: Playing,
}

impl std::fmt::Debug for ImageStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageStore")
            .field("graphics", &self.graphics)
            .field("entries", &self.entries.len())
            .field("avatar_placements", &self.avatar_placements.len())
            .field("picture_placements", &self.picture_placements.len())
            .field("viewer", &self.viewer.is_some())
            .finish_non_exhaustive()
    }
}

impl ImageStore {
    pub fn new(graphics: Graphics) -> Self {
        // Ids start somewhere arbitrary so two instances in one terminal do not clash: the
        // standard library's randomly keyed hasher gives the start (the keys come from the
        // system's random source, so two processes differ however close in time they start),
        // and a counter keeps stores of one process apart should the hasher repeat itself.
        static STORES: AtomicU32 = AtomicU32::new(0);
        let seed = std::hash::RandomState::new()
            .hash_one(STORES.fetch_add(1, Ordering::Relaxed))
            .to_le_bytes();
        let seed = u32::from_le_bytes([seed[0], seed[1], seed[2], seed[3]])
            ^ u32::from_le_bytes([seed[4], seed[5], seed[6], seed[7]]);
        Self {
            graphics,
            entries: HashMap::new(),
            learned: HashMap::new(),
            requests: Vec::new(),
            frame: 0,
            layout_rev: 0,
            viewer: None,
            viewer_seq: 0,
            spinner: 0,
            animating: false,
            unverified: Vec::new(),
            kitty_cells: Vec::new(),
            garbage: Vec::new(),
            next_id: seed,
            #[cfg(any(not(target_family = "wasm"), test))]
            encoder: None,
            avatars: HashMap::new(),
            avatar_requests: Vec::new(),
            next_avatar_id: 1,
            avatar_bytes_by_id: HashMap::new(),
            avatar_bytes_total: 0,
            pending_avatar_rescales: HashMap::new(),
            avatar_placements: Vec::new(),
            avatar_guards: Vec::new(),
            avatar_retries: HashMap::new(),
            browser_avatars_enabled: true,
            picture_placements: Vec::new(),
            picture_guards: Vec::new(),
            picture_retries: HashMap::new(),
            browser_pictures_enabled: true,
            browser_metrics: None,
            emotes: HashMap::new(),
            emote_requests: Vec::new(),
            emote_bytes_by_id: HashMap::new(),
            emote_bytes_total: 0,
            pending_emote_rescales: HashMap::new(),
            emote_rev: 0,
            emotes_painted_over: Vec::new(),
            redraw: false,
            encode_budget: None,
            encoded_this_frame: 0,
            platform: if cfg!(target_family = "wasm") {
                Platform::Browser
            } else {
                Platform::Terminal
            },
            next_bitmap_id: 1,
            pending_decodes: HashMap::new(),
            released_bitmaps: Vec::new(),
            busy_picture_retries: HashMap::new(),
            bitmap_requests: Vec::new(),
            previews: Previews::default(),
            playing: Playing::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.graphics.protocol.is_some()
    }

    pub(crate) fn is_kitty(&self) -> bool {
        matches!(self.graphics.protocol, Some(Protocol::Kitty { .. }))
    }

    /// Whether avatars are placed for the browser's `<canvas>` overlay instead of encoded
    /// as kitty escape sequences.
    pub fn browser_avatars(&self) -> bool {
        self.enabled()
            && self.platform.is_browser()
            && !self.is_kitty()
            && self.browser_avatars_enabled
    }

    /// Enables or disables browser `<canvas>` avatar placements (default: enabled on
    /// [`Platform::Browser`]). Used by tests and the CPU-throttled benchmark.
    #[cfg(any(test, feature = "bench-pictures"))]
    pub fn set_browser_avatars(&mut self, enabled: bool) {
        self.browser_avatars_enabled = enabled;
        if !enabled {
            self.avatar_placements.clear();
            self.avatar_guards.clear();
            self.avatar_retries.clear();
        }
    }

    /// Whether message and viewer pictures are placed as real `<canvas>` overlays in the
    /// browser instead of sampling RGBA into wasm for half-blocks.
    pub fn browser_pictures(&self) -> bool {
        self.enabled()
            && self.platform.is_browser()
            && !self.is_kitty()
            && self.browser_pictures_enabled
    }

    /// Enables or disables real `<canvas>` browser pictures (`false` when
    /// `images = "halfblocks"`).
    pub fn set_browser_pictures(&mut self, enabled: bool) {
        self.browser_pictures_enabled = enabled;
        if !enabled {
            self.picture_placements.clear();
            self.picture_guards.clear();
            self.picture_retries.clear();
        }
    }

    /// Updates measured browser cell size, device pixel ratio, and viewport CSS pixel
    /// dimensions. Updates `graphics.font` (bumping `layout_rev` when changed) so
    /// `fit_cells` gives every picture its true aspect-ratio cell box.
    pub fn set_browser_metrics(
        &mut self,
        cell_w: f32,
        cell_h: f32,
        dpr: f64,
        viewport_px: (f64, f64),
    ) {
        if !(cell_w.is_finite() && cell_h.is_finite() && cell_w > 0.0 && cell_h > 0.0) {
            return;
        }
        let dpr = if dpr.is_finite() && dpr > 0.0 {
            dpr
        } else {
            1.0
        };
        let vw = if viewport_px.0.is_finite() && viewport_px.0 > 0.0 {
            viewport_px.0
        } else {
            f64::from(MAX_COLS) * f64::from(cell_w)
        };
        let vh = if viewport_px.1.is_finite() && viewport_px.1 > 0.0 {
            viewport_px.1
        } else {
            f64::from(MAX_ROWS) * f64::from(cell_h)
        };
        let font = (
            cell_w.round().clamp(1.0, f32::from(u16::MAX)) as u16,
            cell_h.round().clamp(1.0, f32::from(u16::MAX)) as u16,
        );
        if self.graphics.font != font {
            self.graphics.font = font;
            self.layout_rev += 1;
        }
        self.browser_metrics = Some(BrowserMetrics {
            cell_w,
            cell_h,
            dpr,
            viewport_px: (vw, vh),
        });
    }

    /// Device-pixel ceiling for browser `createImageBitmap` decoding and server
    /// thumbnails: half-block ceilings when `images = "halfblocks"`, or real cell-box /
    /// window device pixels (capped at [`BROWSER_MAX_DECODE_SIDE`]) when real `<canvas>`
    /// pictures are enabled.
    pub fn browser_decode_target(&self, full: bool) -> (u32, u32) {
        if !self.browser_pictures() {
            return browser_bitmap_target(full);
        }
        let max_side = f64::from(BROWSER_MAX_DECODE_SIDE);
        match self.browser_metrics {
            Some(m) if full => (
                (m.viewport_px.0 * m.dpr).round().clamp(1.0, max_side) as u32,
                (m.viewport_px.1 * m.dpr).round().clamp(1.0, max_side) as u32,
            ),
            Some(m) => (
                (f64::from(MAX_COLS) * f64::from(m.cell_w) * m.dpr)
                    .round()
                    .clamp(1.0, max_side) as u32,
                (f64::from(MAX_ROWS) * f64::from(m.cell_h) * m.dpr)
                    .round()
                    .clamp(1.0, max_side) as u32,
            ),
            None if full => (1280, 720),
            None => (
                (u32::from(MAX_COLS) * u32::from(self.graphics.font.0.max(1)))
                    .min(BROWSER_MAX_DECODE_SIDE),
                (u32::from(MAX_ROWS) * u32::from(self.graphics.font.1.max(1)))
                    .min(BROWSER_MAX_DECODE_SIDE),
            ),
        }
    }

    fn cache_bytes(&self) -> usize {
        if self.platform.is_browser() {
            BROWSER_CACHE_BYTES
        } else {
            CACHE_BYTES
        }
    }

    fn max_avatar_entries(&self) -> usize {
        if self.platform.is_browser() {
            BROWSER_AVATAR_ENTRIES
        } else {
            AVATAR_ENTRIES
        }
    }

    fn insert_browser_avatar(&mut self, id: u64, avatar: BrowserAvatar) {
        let added = avatar.bytes.len();
        if let Some(prev) = self.avatar_bytes_by_id.insert(id, avatar) {
            self.avatar_bytes_total = self.avatar_bytes_total.saturating_sub(prev.bytes.len());
        }
        self.avatar_bytes_total = self.avatar_bytes_total.saturating_add(added);
    }

    fn remove_browser_avatar(&mut self, id: u64) {
        if let Some(prev) = self.avatar_bytes_by_id.remove(&id) {
            self.avatar_bytes_total = self.avatar_bytes_total.saturating_sub(prev.bytes.len());
        }
    }

    fn clear_browser_avatars(&mut self) {
        self.avatar_bytes_by_id.clear();
        self.avatar_bytes_total = 0;
    }

    fn insert_browser_emote(&mut self, id: u64, emote: BrowserAvatar) {
        let added = emote.bytes.len();
        if let Some(prev) = self.emote_bytes_by_id.insert(id, emote) {
            self.emote_bytes_total = self.emote_bytes_total.saturating_sub(prev.bytes.len());
        }
        self.emote_bytes_total = self.emote_bytes_total.saturating_add(added);
    }

    fn remove_browser_emote(&mut self, id: u64) {
        if let Some(prev) = self.emote_bytes_by_id.remove(&id) {
            self.emote_bytes_total = self.emote_bytes_total.saturating_sub(prev.bytes.len());
        }
    }

    fn clear_browser_emotes(&mut self) {
        self.emote_bytes_by_id.clear();
        self.emote_bytes_total = 0;
    }

    /// Limits how many inline pictures may be encoded in a single frame (`None` for
    /// unlimited, the terminal default).
    pub fn set_encode_budget(&mut self, budget: Option<usize>) {
        self.encode_budget = budget;
    }

    /// Updates which platform this store is serving, invalidating cached layouts if it
    /// changed (e.g. browser pre-download dimension limits).
    pub fn set_platform(&mut self, platform: Platform) {
        if self.platform != platform {
            self.platform = platform;
            self.layout_rev += 1;
            if !platform.is_browser() {
                self.clear_browser_avatars();
                self.pending_avatar_rescales.clear();
                self.clear_browser_emotes();
                self.pending_emote_rescales.clear();
                self.bitmap_requests
                    .retain(|req| !matches!(req, OsRequest::DownscaleAvatar { .. }));
                self.avatar_placements.clear();
                self.avatar_guards.clear();
                self.avatar_retries.clear();
                self.picture_placements.clear();
                self.picture_guards.clear();
                self.picture_retries.clear();
                self.browser_metrics = None;
            }
        }
    }

    /// Viewer encodings are then done on a thread and delivered through `sender`.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn set_encoder(&mut self, sender: UnboundedSender<EncodeDone>) {
        self.encoder = Some(sender);
    }

    fn fresh_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        self.next_id
    }

    fn discard(garbage: &mut Vec<u32>, encoded: impl IntoIterator<Item = Encoded>) {
        // Only what the terminal may have received needs deleting there, but an id it
        // never saw does no harm either.
        garbage.extend(encoded.into_iter().filter_map(|encoded| encoded.kitty_id));
    }

    // ----- layout --------------------------------------------------------------------

    /// How the picture of a message is laid out in a pane `width` columns wide.
    pub fn slot(&self, info: &ImageInfo, width: usize) -> Slot {
        if !self.enabled() {
            return Slot::Off;
        }
        match self.entries.get(&info.key).map(|entry| &entry.state) {
            Some(State::Failed(reason)) => return Slot::Failed(reason.clone()),
            Some(State::Ready { .. }) => {}
            Some(State::Loading { .. }) | None => {
                if let Some(reason) = browser_skip_download_reason(self.platform, info) {
                    return Slot::Failed(reason.to_owned());
                }
            }
        }
        let mut limit = inline_limit(width);
        if info.sticker {
            limit = (
                limit.0.min(STICKER_MAX_CELLS.0),
                limit.1.min(STICKER_MAX_CELLS.1),
            );
        }
        match info.dimensions.or(self.learned.get(&info.key).copied()) {
            Some(pixels) => {
                let (cols, rows) = fit_cells(pixels, self.graphics.font, limit);
                Slot::Cells(cols, rows)
            }
            None => Slot::Cells(UNKNOWN_CELLS.0.min(limit.0), UNKNOWN_CELLS.1.min(limit.1)),
        }
    }

    // ----- frames --------------------------------------------------------------------

    pub fn begin_frame(&mut self) {
        self.settle_motions();
        self.frame += 1;
        self.animating = false;
        self.unverified.clear();
        self.kitty_cells.clear();
        self.encoded_this_frame = 0;
        self.avatar_placements.clear();
        self.avatar_guards.clear();
        self.picture_placements.clear();
        self.picture_guards.clear();
    }

    /// Advances the loading indicator and releases any browser avatar/picture retry
    /// cooldowns that have elapsed. True if a redraw is due.
    pub fn tick(&mut self) -> bool {
        self.spinner = (self.spinner + 1) % SPINNER.len();
        let mut retry_due = false;
        let now = Instant::now();
        if !self.avatar_retries.is_empty() || !self.picture_retries.is_empty() {
            for retry in self
                .avatar_retries
                .values_mut()
                .chain(self.picture_retries.values_mut())
            {
                if retry.retry_at.is_some_and(|at| at <= now) {
                    // Keep `failures` so a consecutive failure doubles the backoff; cleared
                    // once a draw actually succeeds (`on_browser_avatar_succeeded` /
                    // `on_browser_picture_succeeded`).
                    retry.retry_at = None;
                    retry_due = true;
                }
            }
        }
        for small in self.avatars.values_mut() {
            if let SmallState::RetryLater { retry_at } = &mut small.state
                && retry_at.is_some_and(|at| at <= now)
            {
                *retry_at = None;
                retry_due = true;
            }
        }
        for retry_at in self.busy_picture_retries.values_mut() {
            if retry_at.is_some_and(|at| at <= now) {
                *retry_at = None;
                retry_due = true;
            }
        }
        self.animating || retry_due || self.playing.due(self.frame)
    }

    /// The current frame of the loading indicator; calling this means it is on screen.
    pub fn spinner(&mut self) -> &'static str {
        self.animating = true;
        SPINNER.get(self.spinner).copied().unwrap_or_default()
    }

    /// The blurred preview `hash` stands for, for a picture of `size` in cells that is
    /// not there (yet, or any more). Asks nothing of anybody: the hash came with the
    /// message.
    pub fn preview(&mut self, hash: &BlurHash, size: (u16, u16)) -> Option<&HalfblockGrid> {
        self.previews.get(hash, size)
    }

    /// Makes sure the picture is in the cache or on its way. Called for every picture
    /// on screen or near it.
    pub fn request(&mut self, info: &ImageInfo) {
        if !self.enabled() {
            return;
        }
        let frame = self.frame;
        let skip_reason = browser_skip_download_reason(self.platform, info);
        if let Some(entry) = self.entries.get_mut(&info.key) {
            entry.used = frame;
            match entry.state {
                State::Ready { .. } => return,
                State::Failed(_) => {
                    if self
                        .busy_picture_retries
                        .get(&info.key)
                        .is_some_and(|retry_at| retry_at.is_none_or(|at| Instant::now() >= at))
                    {
                        self.busy_picture_retries.remove(&info.key);
                    } else {
                        return;
                    }
                }
                State::Loading { since }
                    if since.elapsed() < REQUEST_TIMEOUT && skip_reason.is_none() =>
                {
                    return;
                }
                State::Loading { .. } => {}
            }
        }
        if let Some(reason) = skip_reason {
            self.layout_rev += 1;
            self.insert(&info.key, State::Failed(reason.to_owned()));
            return;
        }
        match &info.source {
            ImageSource::Demo => {
                #[cfg(target_family = "wasm")]
                if self.browser_pictures() && info.key == crate::model::DEMO_ANIMATION {
                    let bytes = super::demo::demo_animation(&info.key);
                    if !bytes.is_empty() {
                        self.insert(
                            &info.key,
                            State::Loading {
                                since: Instant::now(),
                            },
                        );
                        self.on_image_bytes(
                            &info.key,
                            false,
                            bytes,
                            "image/gif",
                            (240, 160),
                            (240, 160),
                            true,
                            true,
                        );
                        return;
                    }
                }
                let size = info.dimensions.unwrap_or(THUMBNAIL_PIXELS);
                let pixels = Arc::new(demo_still(&info.key, size));
                self.insert(
                    &info.key,
                    State::Ready {
                        pixels: Some(pixels),
                        encoded: None,
                        bitmap_id: None,
                        bitmap_size: None,
                        sample_requested: false,
                    },
                );
            }
            ImageSource::Matrix(media) => {
                self.insert(
                    &info.key,
                    State::Loading {
                        since: Instant::now(),
                    },
                );
                self.requests.push(Request {
                    key: info.key.clone(),
                    media: media.clone(),
                    size: info.size,
                    full: false,
                    max_pixels: self
                        .platform
                        .is_browser()
                        .then(|| self.browser_decode_target(false)),
                });
            }
        }
    }

    /// The requests made since the last call, for the worker.
    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    fn release_bitmap_id(&mut self, id: u64) {
        self.released_bitmaps.push(id);
        self.picture_retries.remove(&id);
    }

    fn insert(&mut self, key: &str, state: State) {
        let entry = Entry {
            state,
            used: self.frame,
        };
        if let Some(Entry {
            state: State::Ready {
                encoded, bitmap_id, ..
            },
            ..
        }) = self.entries.insert(key.to_owned(), entry)
        {
            Self::discard(&mut self.garbage, encoded);
            if let Some(id) = bitmap_id {
                self.release_bitmap_id(id);
            }
        }
        self.evict();
    }

    /// Drops the pictures unused for longest until the cache is within its limits.
    /// What was used in the current frame always stays.
    fn evict(&mut self) {
        let cache_bytes = self.cache_bytes();
        loop {
            let bytes: usize = self.entries.values().map(Entry::bytes).sum();
            if bytes <= cache_bytes && self.entries.len() <= CACHE_ENTRIES {
                return;
            }
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| entry.used < self.frame)
                .filter(|(_, entry)| !matches!(entry.state, State::Loading { .. }))
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest else { return };
            self.busy_picture_retries.remove(&key);
            match self.entries.remove(&key).map(|entry| entry.state) {
                Some(State::Ready {
                    encoded, bitmap_id, ..
                }) => {
                    Self::discard(&mut self.garbage, encoded);
                    if let Some(id) = bitmap_id {
                        self.release_bitmap_id(id);
                    }
                }
                // Its one line becomes space for a picture again: lay out anew.
                Some(State::Failed(_)) => self.layout_rev += 1,
                _ => {}
            }
        }
    }

    /// Remembers the size found by decoding. Bounded: when full, only the sizes of
    /// pictures still in the cache are kept.
    fn learn(&mut self, key: &str, size: (u32, u32)) {
        if self.learned.len() >= LEARNED_ENTRIES && !self.learned.contains_key(key) {
            let entries = &self.entries;
            self.learned.retain(|key, _| entries.contains_key(key));
            self.layout_rev += 1;
        }
        self.learned.insert(key.to_owned(), size);
    }

    /// Forgets everything, for another account: the cache, the viewer, what was asked
    /// for. Results still on their way are then ignored. The terminal is told to free
    /// its copies with the next [`ImageStore::cleanup_sequence`].
    pub fn clear(&mut self) {
        self.close_viewer();
        self.forget_encoded();
        self.clear_browser_avatars();
        self.clear_browser_emotes();
        let Self {
            entries,
            learned,
            requests,
            layout_rev,
            unverified,
            kitty_cells,
            avatars,
            avatar_requests,
            pending_avatar_rescales,
            avatar_placements,
            avatar_guards,
            avatar_retries,
            picture_placements,
            picture_guards,
            picture_retries,
            emotes,
            emote_requests,
            pending_emote_rescales,
            emote_rev,
            emotes_painted_over,
            pending_decodes,
            released_bitmaps,
            busy_picture_retries,
            bitmap_requests,
            previews,
            playing,
            // Emptied just now.
            viewer: _,
            avatar_bytes_by_id: _,
            avatar_bytes_total: _,
            emote_bytes_by_id: _,
            emote_bytes_total: _,
            // What the terminal still holds: it is told to free that with the next frame.
            garbage: _,
            // What the terminal or the browser can show, and how.
            graphics: _,
            #[cfg(any(not(target_family = "wasm"), test))]
                encoder: _,
            browser_avatars_enabled: _,
            browser_pictures_enabled: _,
            browser_metrics: _,
            encode_budget: _,
            platform: _,
            // Of the frame.
            frame: _,
            spinner: _,
            animating: _,
            redraw: _,
            encoded_this_frame: _,
            // They count on: a late result is not taken for a new picture's.
            viewer_seq: _,
            next_id: _,
            next_avatar_id: _,
            next_bitmap_id: _,
        } = self;
        for entry in entries.values() {
            if let State::Ready {
                bitmap_id: Some(id),
                ..
            } = entry.state
            {
                released_bitmaps.push(id);
            }
        }
        for (id, _) in pending_decodes.drain() {
            released_bitmaps.push(id);
        }
        bitmap_requests.clear();
        entries.clear();
        learned.clear();
        requests.clear();
        unverified.clear();
        kitty_cells.clear();
        avatars.clear();
        avatar_requests.clear();
        pending_avatar_rescales.clear();
        avatar_placements.clear();
        avatar_guards.clear();
        avatar_retries.clear();
        picture_placements.clear();
        picture_guards.clear();
        picture_retries.clear();
        busy_picture_retries.clear();
        emotes.clear();
        emote_requests.clear();
        pending_emote_rescales.clear();
        emotes_painted_over.clear();
        previews.clear();
        playing.clear();
        *layout_rev += 1;
        *emote_rev += 1;
    }

    /// Releases cached inline browser bitmaps (and halfblocks-sampled inline entries in the
    /// browser) and drops in-flight inline fetches when leaving a room, keeping learned
    /// dimensions, avatars, emotes, and any open viewer intact.
    pub fn release_inline_bitmaps(&mut self) {
        let mut dropped_ids = std::collections::HashSet::new();
        self.pending_decodes.retain(|&id, pending| {
            if !pending.full {
                dropped_ids.insert(id);
                self.released_bitmaps.push(id);
                self.picture_retries.remove(&id);
                if let Some(aid) = pending.anim_id {
                    self.playing.end_browser_anim_decode(aid);
                }
                false
            } else {
                true
            }
        });
        if !dropped_ids.is_empty() {
            self.bitmap_requests.retain(|req| {
                !matches!(
                    req,
                    OsRequest::DecodeImage { id, .. } | OsRequest::SampleBitmapRgba { id, .. }
                        if dropped_ids.contains(id)
                )
            });
        }
        self.requests.retain(|req| req.full);
        let browser = self.platform.is_browser();
        self.entries.retain(|_, entry| match &mut entry.state {
            State::Ready {
                bitmap_id: Some(id),
                encoded,
                ..
            } => {
                let id = *id;
                Self::discard(&mut self.garbage, encoded.take());
                self.released_bitmaps.push(id);
                self.picture_retries.remove(&id);
                false
            }
            State::Ready {
                bitmap_id: None,
                encoded,
                ..
            } if browser => {
                Self::discard(&mut self.garbage, encoded.take());
                false
            }
            State::Loading { .. } => false,
            State::Ready {
                bitmap_id: None, ..
            }
            | State::Failed(_) => true,
        });
    }

    // ----- room pictures -------------------------------------------------------------

    fn queue_avatar_if_needed(&mut self, url: &str) -> bool {
        let wanted = match self.avatars.get(url).map(|avatar| &avatar.state) {
            None => true,
            Some(SmallState::Loading { since }) => since.elapsed() >= REQUEST_TIMEOUT,
            Some(SmallState::RetryLater { retry_at }) => {
                retry_at.is_none_or(|at| Instant::now() >= at)
            }
            Some(
                SmallState::Failed { .. }
                | SmallState::Ready { .. }
                | SmallState::BrowserReady { .. },
            ) => false,
        };
        if wanted {
            let (failures, timeouts) = self
                .avatars
                .get(url)
                .map_or((0, 0), |existing| (existing.failures, existing.timeouts));
            self.avatars.insert(
                url.to_owned(),
                Small {
                    state: SmallState::Loading {
                        since: Instant::now(),
                    },
                    used: self.frame,
                    failures,
                    timeouts,
                },
            );
            self.avatar_requests.push(url.to_owned());
            self.evict_avatars();
        }
        wanted
    }

    /// Ensures `url` is queued for download (even on non-kitty terminals) and returns its
    /// decoded pixels immediately when already cached.
    pub fn request_avatar(&mut self, url: &str) -> Option<Pixels> {
        if self.queue_avatar_if_needed(url) {
            return None;
        }
        let avatar = self.avatars.get_mut(url)?;
        avatar.used = self.frame;
        match &avatar.state {
            SmallState::Ready { pixels, .. } => Some(Arc::clone(pixels)),
            SmallState::Loading { .. }
            | SmallState::Failed { .. }
            | SmallState::RetryLater { .. }
            | SmallState::BrowserReady { .. } => None,
        }
    }

    /// The picture of a room or a person ready to draw into `cells` (columns and rows),
    /// if there is one yet. Asks for it otherwise. Only with real graphics: two cells of
    /// half blocks are four pixels. `covered` as for [`ImageStore::inline`].
    ///
    /// It is made for each size it is drawn at, and kept for each: the room list draws
    /// it four cells by two with room previews on, everything else two by one, and the
    /// two are on screen together or take turns in a narrow window.
    pub fn avatar(&mut self, url: &str, cells: (u16, u16), covered: bool) -> Option<&mut Encoded> {
        if !self.is_kitty() {
            return None;
        }
        let graphics = self.graphics;
        let frame = self.frame;
        if self.queue_avatar_if_needed(url) {
            return None;
        }
        let missing = matches!(
            &self.avatars.get(url)?.state,
            SmallState::Ready { encoded, .. } if !encoded.iter().any(|e| e.size == cells)
        );
        let id = if missing && !covered {
            self.fresh_id()
        } else {
            0
        };
        let avatar = self.avatars.get_mut(url)?;
        avatar.used = frame;
        let SmallState::Ready {
            pixels, encoded, ..
        } = &mut avatar.state
        else {
            return None;
        };
        if missing {
            if covered {
                return None;
            }
            // Made before any other makes room: a size that cannot be made pushes
            // out none.
            encoded.push(encode_avatar(pixels, graphics, id, cells)?);
        }
        let at = encoded.iter().position(|e| e.size == cells)?;
        encoded.get_mut(at)?.drawn = frame;
        encoded.get_mut(at..)?.rotate_left(1);
        // Over the limit, the sizes drawn at longest ago make room, but none drawn in
        // this frame: that one is on the screen, and deleting it would blank it. Nor
        // one drawn in the frame before, which this frame may not have come to yet:
        // a picture drawn at more sizes every frame would otherwise make, send and
        // delete them again each time. As they are in the order drawn, once the first
        // must stay all must; then the picture keeps more, until two frames in a row
        // draw fewer of them.
        while encoded.len() > AVATAR_SIZES
            && encoded
                .first()
                .is_some_and(|oldest| oldest.drawn + 1 < frame)
        {
            Self::discard(&mut self.garbage, Some(encoded.remove(0)));
        }
        encoded
            .last_mut()
            .filter(|encoded| encoded.shown || !covered)
    }

    /// Records an avatar placement for the current browser frame instead of encoding
    /// kitty sequences, using the exact same download/decode/eviction path as kitty.
    /// Returns `true` when the avatar is decoded and placed (not loading, failed,
    /// covered, or in canvas-creation retry cooldown), so the caller can clear the
    /// underlying initial tile.
    pub fn place_avatar(
        &mut self,
        url: &str,
        area: Rect,
        skip: u16,
        total_rows: u16,
        kind: AvatarKind,
        covered: bool,
    ) -> bool {
        if !self.browser_avatars() || area.width == 0 || area.height == 0 {
            return false;
        }
        let frame = self.frame;
        if self.queue_avatar_if_needed(url) {
            return false;
        }
        let Some(avatar) = self.avatars.get_mut(url) else {
            return false;
        };
        avatar.used = frame;
        if covered {
            return false;
        }
        let SmallState::BrowserReady { id } = avatar.state else {
            return false;
        };
        if id == 0 {
            return false;
        }
        if let Some(retry) = self.avatar_retries.get_mut(&id)
            && let Some(retry_at) = retry.retry_at
        {
            if Instant::now() < retry_at {
                return false;
            }
            retry.retry_at = None;
        }
        self.avatar_placements.push(AvatarPlacement {
            id,
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            skip,
            total_rows: total_rows.max(area.height),
            kind,
        });
        self.avatar_guards.push(BrowserAvatarGuard::default());
        true
    }

    /// Attaches pre-clear tile cells and expected cleared cells to the placement just
    /// recorded by [`Self::place_avatar`].
    pub(crate) fn set_last_avatar_guard(&mut self, guard: BrowserAvatarGuard) {
        if let Some(slot) = self.avatar_guards.last_mut() {
            *slot = guard;
        }
    }

    fn verify_list<T>(
        placements: &mut Vec<T>,
        guards: &mut Vec<BrowserAvatarGuard>,
        intact: &impl Fn(u16, u16, Color, Color, Modifier) -> bool,
        is_cutout: &impl Fn(u16, u16) -> bool,
    ) -> Vec<SavedAvatarCell> {
        if placements.is_empty() {
            return Vec::new();
        }
        let mut restore = Vec::new();
        let mut kept_placements = Vec::with_capacity(placements.len());
        let mut kept_guards = Vec::with_capacity(guards.len());
        for (placement, guard) in placements.drain(..).zip(guards.drain(..)) {
            let mut uncovered_count = 0usize;
            let mut still_clear = true;
            for cell in &guard.cells {
                if is_cutout(cell.x, cell.y) {
                    continue;
                }
                uncovered_count += 1;
                if !intact(
                    cell.x,
                    cell.y,
                    cell.expected_fg,
                    cell.expected_bg,
                    cell.expected_modifier,
                ) {
                    still_clear = false;
                    break;
                }
            }
            if uncovered_count > 0 && still_clear {
                kept_placements.push(placement);
                kept_guards.push(guard);
            } else {
                for cell in guard.cells {
                    if intact(
                        cell.x,
                        cell.y,
                        cell.expected_fg,
                        cell.expected_bg,
                        cell.expected_modifier,
                    ) {
                        restore.push(cell);
                    }
                }
            }
        }
        *placements = kept_placements;
        *guards = kept_guards;
        restore
    }

    /// End-of-frame verification for browser avatar placements (mirroring kitty's
    /// [`Self::verify`]): cells inside `is_cutout` are legitimately covered by a clipped
    /// non-dimming overlay, so placements stay mounted when at least one cell lies outside
    /// all cutouts and every uncovered cell still holds its sentinel. Placements that are
    /// 100% inside cutouts or overwritten outside cutouts are dropped, returning any
    /// still-cleared cells so the caller restores their initial tiles without clobbering
    /// the overwritten cells.
    pub(crate) fn verify_browser_avatars(
        &mut self,
        intact: impl Fn(u16, u16, Color, Color, Modifier) -> bool,
        is_cutout: impl Fn(u16, u16) -> bool,
    ) -> Vec<SavedAvatarCell> {
        Self::verify_list(
            &mut self.avatar_placements,
            &mut self.avatar_guards,
            &intact,
            &is_cutout,
        )
    }

    /// End-of-frame verification for browser picture placements: cells inside `is_cutout`
    /// are legitimately covered by a clipped non-dimming overlay; placements 100% inside
    /// cutouts or overwritten outside cutouts are dropped and any still-cleared cells are
    /// returned to restore.
    pub(crate) fn verify_browser_pictures(
        &mut self,
        intact: impl Fn(u16, u16, Color, Color, Modifier) -> bool,
        is_cutout: impl Fn(u16, u16) -> bool,
    ) -> Vec<SavedAvatarCell> {
        Self::verify_list(
            &mut self.picture_placements,
            &mut self.picture_guards,
            &intact,
            &is_cutout,
        )
    }

    /// Records that the browser could not create or paint a `<canvas>` / `<img>` for `id`:
    /// drops it from the current frame's placements and suppresses placement with per-picture
    /// exponential backoff (`1 s` -> `60 s`) so the coloured initial tile or `:shortcode:`
    /// fallback stays visible instead of blinking every second.
    pub fn on_browser_avatar_failed(&mut self, id: u64) {
        self.record_avatar_failure_at(id, Instant::now());
        if self.emote_bytes_by_id.contains_key(&id) {
            self.emote_rev += 1;
        }
    }

    /// Records that the browser successfully synced `<canvas>` / `<img>` placement(s) for
    /// `id`, resetting any retry backoff accumulated from earlier failures.
    pub fn on_browser_avatar_succeeded(&mut self, id: u64) {
        if !self.avatar_retries.is_empty()
            && self.avatar_retries.remove(&id).is_some()
            && self.emote_bytes_by_id.contains_key(&id)
        {
            self.emote_rev += 1;
        }
    }

    /// Next retry deadline for a failed browser avatar `id`, if it is currently backed off.
    pub fn avatar_retry_at(&self, id: u64) -> Option<Instant> {
        self.avatar_retries
            .get(&id)
            .and_then(|retry| retry.retry_at)
    }

    /// Whether `id` still corresponds to an active, non-evicted, non-superseded
    /// `OsRequest::DownscaleAvatar` job (`images N1`).
    pub fn has_pending_avatar_rescale(&self, id: u64) -> bool {
        self.pending_avatar_rescales.contains_key(&id)
            || self.pending_emote_rescales.contains_key(&id)
    }

    #[cfg(test)]
    pub(crate) fn expire_avatar_retry_for_test(&mut self, url: &str) {
        if let Some(avatar) = self.avatars.get_mut(url)
            && let SmallState::RetryLater { retry_at } = &mut avatar.state
        {
            *retry_at = Some(Instant::now() - Duration::from_millis(1));
        }
    }

    fn record_retry_failure_at<T>(
        retries: &mut HashMap<u64, BrowserAvatarRetry>,
        placements: &mut Vec<T>,
        guards: &mut Vec<BrowserAvatarGuard>,
        id: u64,
        now: Instant,
        get_id: impl Fn(&T) -> u64,
    ) -> Duration {
        if id == 0 {
            return Duration::ZERO;
        }
        let entry = retries.entry(id).or_default();
        entry.failures = entry.failures.saturating_add(1);
        let wait = browser_avatar_retry_wait(entry.failures);
        entry.retry_at = Some(now + wait);
        let mut kept_placements = Vec::with_capacity(placements.len());
        let mut kept_guards = Vec::with_capacity(guards.len());
        for (placement, guard) in placements.drain(..).zip(guards.drain(..)) {
            if get_id(&placement) != id {
                kept_placements.push(placement);
                kept_guards.push(guard);
            }
        }
        *placements = kept_placements;
        *guards = kept_guards;
        wait
    }

    fn record_avatar_failure_at(&mut self, id: u64, now: Instant) -> Duration {
        Self::record_retry_failure_at(
            &mut self.avatar_retries,
            &mut self.avatar_placements,
            &mut self.avatar_guards,
            id,
            now,
            |p| p.id,
        )
    }

    fn retry_in_cooldown(retries: &mut HashMap<u64, BrowserAvatarRetry>, id: u64) -> bool {
        if let Some(retry) = retries.get_mut(&id)
            && let Some(retry_at) = retry.retry_at
        {
            if Instant::now() < retry_at {
                return true;
            }
            retry.retry_at = None;
        }
        false
    }

    fn is_in_cooldown(retries: &HashMap<u64, BrowserAvatarRetry>, id: u64) -> bool {
        retries
            .get(&id)
            .and_then(|r| r.retry_at)
            .is_some_and(|at| Instant::now() < at)
    }

    /// Records a real inline picture `<canvas>` placement for the current browser frame.
    /// Returns `true` when the bitmap is decoded, not covered, and not in retry cooldown.
    pub fn place_inline_picture(
        &mut self,
        key: &str,
        area: Rect,
        skip: u16,
        total_rows: u16,
        play_mark: bool,
        covered: bool,
    ) -> bool {
        if !self.browser_pictures() || area.width == 0 || area.height == 0 {
            return false;
        }
        let frame = self.frame;
        let Some(entry) = self.entries.get_mut(key) else {
            return false;
        };
        entry.used = frame;
        if covered {
            return false;
        }
        let State::Ready {
            bitmap_id: Some(id),
            ..
        } = entry.state
        else {
            return false;
        };
        if id == 0 || Self::retry_in_cooldown(&mut self.picture_retries, id) {
            return false;
        }
        self.picture_placements.push(PicturePlacement {
            id,
            anim_id: None,
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            skip,
            total_rows: total_rows.max(area.height),
            kind: PictureKind::Inline { play_mark },
            plays: false,
            gif_badge: false,
        });
        self.picture_guards.push(BrowserAvatarGuard::default());
        true
    }

    /// Records the viewer `<canvas>` placement for the current browser frame. Returns `true`
    /// when the viewer bitmap is decoded, not covered, and not in retry cooldown.
    pub fn place_viewer_picture(&mut self, area: Rect, covered: bool) -> bool {
        if !self.browser_pictures() || area.width == 0 || area.height == 0 || covered {
            return false;
        }
        let Some(viewer) = self.viewer.as_ref() else {
            return false;
        };
        let ViewerState::Ready {
            bitmap_id: Some(id),
            ..
        } = viewer.state
        else {
            return false;
        };
        if id == 0 || Self::retry_in_cooldown(&mut self.picture_retries, id) {
            return false;
        }
        self.picture_placements.push(PicturePlacement {
            id,
            anim_id: None,
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            skip: 0,
            total_rows: area.height,
            kind: PictureKind::Viewer,
            plays: false,
            gif_badge: false,
        });
        self.picture_guards.push(BrowserAvatarGuard::default());
        true
    }

    /// True when `key` holds a decoded `ImageBitmap` ready for browser `<canvas>` drawing
    /// and is not in canvas-failure retry cooldown (used when `covered` is true so covered
    /// real pictures do not trigger `SampleBitmapRgba`).
    pub(crate) fn is_inline_picture_bitmap_ready(&self, key: &str) -> bool {
        self.browser_pictures()
            && matches!(
                self.entries.get(key),
                Some(Entry {
                    state: State::Ready {
                        bitmap_id: Some(id),
                        ..
                    },
                    ..
                }) if *id != 0 && !Self::is_in_cooldown(&self.picture_retries, *id)
            )
    }

    /// True when the viewer holds a decoded `ImageBitmap` ready for browser `<canvas>`
    /// drawing and is not in canvas-failure retry cooldown.
    pub(crate) fn is_viewer_bitmap_ready(&self) -> bool {
        self.browser_pictures()
            && matches!(
                self.viewer.as_ref().map(|v| &v.state),
                Some(ViewerState::Ready {
                    bitmap_id: Some(id),
                    ..
                }) if *id != 0 && !Self::is_in_cooldown(&self.picture_retries, *id)
            )
    }

    /// Attaches pre-clear fallback cells and expected cleared cells to the placement just
    /// recorded by [`Self::place_inline_picture`] or [`Self::place_viewer_picture`].
    pub(crate) fn set_last_picture_guard(&mut self, guard: BrowserAvatarGuard) {
        if let Some(slot) = self.picture_guards.last_mut() {
            *slot = guard;
        }
    }

    /// Records that the browser could not create or paint a `<canvas>` for picture `id`:
    /// drops it from the current frame's placements and enters exponential backoff
    /// (`1 s` -> `60 s`) so the half-block fallback can draw instead.
    pub fn on_browser_picture_failed(&mut self, id: u64) {
        self.record_picture_failure_at(id, Instant::now());
    }

    /// Records that the browser successfully synced `<canvas>` placement(s) for picture
    /// `id`, resetting any retry backoff from earlier failures.
    pub fn on_browser_picture_succeeded(&mut self, id: u64) {
        if !self.picture_retries.is_empty() {
            self.picture_retries.remove(&id);
        }
    }

    fn record_picture_failure_at(&mut self, id: u64, now: Instant) -> Duration {
        Self::record_retry_failure_at(
            &mut self.picture_retries,
            &mut self.picture_placements,
            &mut self.picture_guards,
            id,
            now,
            |p| p.id,
        )
    }

    /// Browser picture placements recorded during the last frame (empty on the terminal).
    pub fn picture_placements(&self) -> &[PicturePlacement] {
        &self.picture_placements
    }

    /// Decoded `ImageBitmap` dimensions `(width, height)` for an active browser picture
    /// `id` from [`Self::picture_placements`], or `None` if evicted or unknown.
    pub fn picture_bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        if id == 0 {
            return None;
        }
        if let Some(viewer) = &self.viewer
            && let ViewerState::Ready {
                bitmap_id: Some(vid),
                bitmap_size,
                ..
            } = viewer.state
            && vid == id
        {
            return bitmap_size;
        }
        self.entries.values().find_map(|entry| match entry.state {
            State::Ready {
                bitmap_id: Some(eid),
                bitmap_size,
                ..
            } if eid == id => bitmap_size,
            State::Loading { .. } | State::Failed(_) | State::Ready { .. } => None,
        })
    }

    /// Browser avatar placements recorded during the last frame (empty on the terminal).
    pub fn avatar_placements(&self) -> &[AvatarPlacement] {
        &self.avatar_placements
    }

    /// Whether a cached browser avatar or custom emoji `id` is still held in the store
    /// (not evicted or cleared).
    pub fn has_avatar(&self, id: u64) -> bool {
        self.avatar_bytes_by_id.contains_key(&id) || self.emote_bytes_by_id.contains_key(&id)
    }

    /// Header-verified compressed bytes and MIME type for an active browser avatar or
    /// custom emoji `id`, or `None` if evicted or unknown. Zero-copy: avoids PNG
    /// re-encoding inside draw.
    pub fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
        let entry = self
            .avatar_bytes_by_id
            .get(&id)
            .or_else(|| self.emote_bytes_by_id.get(&id))?;
        (!entry.bytes.is_empty()).then_some((entry.bytes.as_slice(), entry.mime))
    }

    /// The addresses asked for since the last call, for the worker.
    pub fn take_avatar_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.avatar_requests)
    }

    /// The worker fetched (or failed to fetch) a room's picture (native decoded path, or
    /// failure from either platform).
    pub fn on_avatar(&mut self, url: &str, result: Result<Decoded, String>) {
        // Not asked for (any more), such as after logging out.
        let Some(avatar) = self.avatars.get_mut(url) else {
            return;
        };
        if !matches!(avatar.state, SmallState::Loading { .. }) {
            return;
        }
        match result {
            Ok(decoded) => {
                avatar.failures = 0;
                if !self.platform.is_browser() {
                    avatar.state = SmallState::Ready {
                        pixels: decoded.pixels,
                        encoded: Vec::new(),
                    };
                }
            }
            Err(_) => avatar.fail(),
        }
    }

    /// The worker fetched header-verified compressed avatar bytes on the browser. Compact
    /// static avatars (`<= 512×512`, `<= 64 KiB`, non-animated) are stored directly for
    /// native `<img>` `blob:` URL display; oversized, padded, or animated (GIF/WebP/APNG)
    /// avatars queue an asynchronous browser-side re-encode (`OsRequest::DownscaleAvatar`)
    /// so avatars stay compact and still (frame 0).
    pub fn on_avatar_bytes(
        &mut self,
        url: &str,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    ) {
        let Some(avatar) = self.avatars.get_mut(url) else {
            return;
        };
        if !matches!(avatar.state, SmallState::Loading { .. }) {
            return;
        }
        if bytes.is_empty() || original.0 == 0 || original.1 == 0 {
            avatar.fail();
            return;
        }
        if needs_browser_avatar_reencode(&bytes, mime, original) {
            let rescale_id = self.next_bitmap_id;
            self.next_bitmap_id = self.next_bitmap_id.wrapping_add(1).max(1);
            avatar.state = SmallState::Loading {
                since: Instant::now(),
            };
            // Drop any superseded older rescale id for this same URL so the shell queue
            // cancels it instead of decoding the same avatar twice (`images N1`).
            self.pending_avatar_rescales
                .retain(|_, pending_url| pending_url != url);
            self.pending_avatar_rescales
                .insert(rescale_id, url.to_owned());
            self.bitmap_requests.push(OsRequest::DownscaleAvatar {
                id: rescale_id,
                bytes,
                mime,
                original,
                crop: true,
            });
            return;
        }
        avatar.failures = 0;
        avatar.timeouts = 0;
        let id = self.next_avatar_id;
        self.next_avatar_id = self.next_avatar_id.wrapping_add(1).max(1);
        avatar.state = SmallState::BrowserReady { id };
        self.insert_browser_avatar(id, BrowserAvatar { bytes, mime });
        self.evict_avatars();
    }

    /// Handles the outcome of [`OsRequest::DownscaleAvatar`] from the browser shell.
    /// Returns `true` when visible avatar state changed and a redraw is due.
    pub fn on_browser_avatar_scaled(
        &mut self,
        id: u64,
        result: Result<(Vec<u8>, &'static str), AvatarScaleError>,
    ) -> bool {
        if let Some(url) = self.pending_emote_rescales.remove(&id) {
            return self.finish_browser_emote_scale(&url, result);
        }
        let Some(url) = self.pending_avatar_rescales.remove(&id) else {
            return false;
        };
        let Some(avatar) = self.avatars.get_mut(&url) else {
            return false;
        };
        if !matches!(avatar.state, SmallState::Loading { .. }) {
            return false;
        }
        match result {
            Ok((bytes, mime)) if !bytes.is_empty() => {
                avatar.failures = 0;
                avatar.timeouts = 0;
                let avatar_id = self.next_avatar_id;
                self.next_avatar_id = self.next_avatar_id.wrapping_add(1).max(1);
                avatar.state = SmallState::BrowserReady { id: avatar_id };
                self.insert_browser_avatar(avatar_id, BrowserAvatar { bytes, mime });
                self.evict_avatars();
                true
            }
            Err(AvatarScaleError::RetryLater) => {
                avatar.failures = avatar.failures.saturating_add(1);
                avatar.state = SmallState::RetryLater {
                    retry_at: Some(Instant::now() + browser_avatar_retry_wait(avatar.failures)),
                };
                true
            }
            Err(AvatarScaleError::TimedOut) => {
                avatar.timeouts = avatar.timeouts.saturating_add(1);
                avatar.failures = avatar.failures.saturating_add(1);
                if avatar.timeouts >= AVATAR_TIMEOUT_RETRIES_MAX {
                    avatar.fail();
                } else {
                    avatar.state = SmallState::RetryLater {
                        retry_at: Some(Instant::now() + browser_avatar_retry_wait(avatar.failures)),
                    };
                }
                true
            }
            Ok(_) | Err(AvatarScaleError::Failed) => {
                avatar.fail();
                true
            }
        }
    }

    /// Remembers that the untransmitted picture for `cells` was put into the frame at
    /// this cell.
    pub fn sent_avatar(&mut self, url: &str, cells: (u16, u16), x: u16, y: u16) {
        self.unverified
            .push((Target::Avatar(url.to_owned(), cells), x, y));
    }

    /// Keeps the room pictures within their count and (in the browser) compressed-byte
    /// limits, dropping those unseen for longest.
    fn evict_avatars(&mut self) {
        let limit = self.max_avatar_entries();
        let byte_limit = self.platform.is_browser().then_some(BROWSER_AVATAR_BYTES);
        while self.avatars.len() > limit
            || byte_limit.is_some_and(|cap| self.avatar_bytes_total > cap)
        {
            let over_count = self.avatars.len() > limit;
            let oldest = self
                .avatars
                .iter()
                .filter(|(_, avatar)| avatar.used < self.frame)
                .filter(|(_, avatar)| {
                    over_count || matches!(avatar.state, SmallState::BrowserReady { .. })
                })
                .min_by_key(|(_, avatar)| avatar.used)
                .map(|(url, _)| url.clone());
            let Some(url) = oldest else { return };
            match self.avatars.remove(&url).map(|small| small.state) {
                Some(SmallState::Ready { encoded, .. }) => {
                    Self::discard(&mut self.garbage, encoded);
                }
                Some(SmallState::BrowserReady { id }) => {
                    self.remove_browser_avatar(id);
                    self.avatar_retries.remove(&id);
                }
                Some(SmallState::Loading { .. }) => {
                    // Cancel any queued browser downscale job for an evicted Loading avatar
                    // so the shell queue drops it before decoding (`images N1`).
                    self.pending_avatar_rescales
                        .retain(|_, pending_url| pending_url != &url);
                }
                Some(SmallState::Failed { .. } | SmallState::RetryLater { .. }) | None => {}
            }
        }
    }

    // ----- custom emoji ------------------------------------------------------------

    /// Whether custom emoji are placed as square `<img>` tiles in the browser overlay.
    pub fn browser_emotes(&self) -> bool {
        self.browser_avatars()
    }

    /// Whether custom emoji are drawn as pictures at all: kitty's protocol on native
    /// terminals, or native `<img>` tiles in the browser.
    pub fn emote_pictures(&self) -> bool {
        self.is_kitty() || self.browser_emotes()
    }

    /// Whether the picture of a custom emoji is there to be drawn. Lines are laid out
    /// with two cells for it then, and with its name until then.
    pub fn emote_ready(&self, url: &str) -> bool {
        match self.emotes.get(url).map(|small| &small.state) {
            Some(SmallState::Ready { .. }) => self.is_kitty(),
            Some(SmallState::BrowserReady { id }) => {
                self.browser_emotes()
                    && *id != 0
                    && self.emote_bytes_by_id.contains_key(id)
                    && !Self::is_in_cooldown(&self.avatar_retries, *id)
            }
            Some(
                SmallState::Loading { .. }
                | SmallState::Failed { .. }
                | SmallState::RetryLater { .. },
            )
            | None => false,
        }
    }

    /// Opaque id, compressed bytes, and MIME type of a browser-ready custom emoji.
    pub fn emote_image(&self, url: &str) -> Option<(u64, &[u8], &'static str)> {
        if !self.browser_emotes() {
            return None;
        }
        let SmallState::BrowserReady { id } = self.emotes.get(url)?.state else {
            return None;
        };
        let entry = self.emote_bytes_by_id.get(&id)?;
        (!entry.bytes.is_empty()).then_some((id, entry.bytes.as_slice(), entry.mime))
    }

    /// Opaque id of a browser-ready custom emoji (for the native HTML emoji picker to fetch
    /// bytes via `App::avatar_bytes(id)` without exposing `mxc://` URLs to the DOM layer).
    pub(crate) fn emote_id(&self, url: &str) -> Option<u64> {
        if !self.browser_emotes() {
            return None;
        }
        let SmallState::BrowserReady { id } = self.emotes.get(url)?.state else {
            return None;
        };
        (id != 0
            && self.emote_bytes_by_id.contains_key(&id)
            && !Self::is_in_cooldown(&self.avatar_retries, id))
        .then_some(id)
    }

    /// Makes sure the pictures of the custom emoji that are on screen (or in the open
    /// browser emoji picker) are in the cache or on their way. Called on every frame;
    /// only [`EMOTE_IN_FLIGHT`] are fetched at a time, the others are asked for again in
    /// later frames.
    pub fn request_emotes<'a>(&mut self, urls: impl IntoIterator<Item = &'a str>) {
        if !self.emote_pictures() {
            return;
        }
        let frame = self.frame;
        let mut loading = self
            .emotes
            .values()
            .filter(|small| small.on_its_way())
            .count();
        for url in urls {
            if let Some(small) = self.emotes.get_mut(url) {
                small.used = frame;
                // One the worker never answered (it restarted) is asked for again.
                if let SmallState::Loading { since } = &mut small.state
                    && since.elapsed() >= REQUEST_TIMEOUT
                    && loading < EMOTE_IN_FLIGHT
                {
                    *since = Instant::now();
                    loading += 1;
                    self.emote_requests.push(url.to_owned());
                }
                // One that failed is tried again once its pause is over, and only as
                // it is drawn again.
                if let SmallState::Failed { retry_at } = small.state
                    && Instant::now() >= retry_at
                    && loading < EMOTE_IN_FLIGHT
                {
                    small.state = SmallState::Loading {
                        since: Instant::now(),
                    };
                    loading += 1;
                    self.emote_requests.push(url.to_owned());
                }
                if let SmallState::RetryLater { retry_at } = small.state
                    && retry_at.is_none_or(|at| Instant::now() >= at)
                    && loading < EMOTE_IN_FLIGHT
                {
                    small.state = SmallState::Loading {
                        since: Instant::now(),
                    };
                    loading += 1;
                    self.emote_requests.push(url.to_owned());
                }
                continue;
            }
            if loading >= EMOTE_IN_FLIGHT || !crate::matrix::is_valid_mxc(url) {
                continue;
            }
            loading += 1;
            self.emotes.insert(
                url.to_owned(),
                Small {
                    state: SmallState::Loading {
                        since: Instant::now(),
                    },
                    used: frame,
                    failures: 0,
                    timeouts: 0,
                },
            );
            self.emote_requests.push(url.to_owned());
            self.evict_emotes();
        }
    }

    /// [`ImageStore::request_emotes`] for one.
    #[cfg(test)]
    pub fn request_emote(&mut self, url: &str) {
        self.request_emotes([url]);
    }

    /// The addresses of custom emoji asked for since the last call, for the worker.
    pub fn take_emote_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.emote_requests)
    }

    /// The worker fetched (or failed to fetch) a custom emoji's picture (native decoded
    /// path, or failure from either platform).
    pub fn on_emote(&mut self, url: &str, result: Result<Decoded, String>) {
        // Not asked for (any more), such as after logging out.
        let Some(small) = self.emotes.get_mut(url) else {
            return;
        };
        if !matches!(small.state, SmallState::Loading { .. }) {
            return;
        }
        match result {
            Ok(decoded) => {
                if !self.platform.is_browser() {
                    // Two cells instead of the name: the lines are laid out again.
                    self.emote_rev += 1;
                    small.failures = 0;
                    small.state = SmallState::Ready {
                        pixels: decoded.pixels,
                        encoded: Vec::new(),
                    };
                    // It may have been asked for many frames ago. Room for it is made by
                    // dropping others: gone at once, it would only be fetched again.
                    small.used = self.frame;
                    self.evict_emotes();
                }
            }
            // The name stays where it is, and the picture is tried again later.
            Err(_) => small.fail(),
        }
    }

    /// The worker fetched header-verified compressed custom emoji bytes on the browser.
    /// Compact static emoji (`<= 512×512`, `<= 64 KiB`, non-animated) are stored directly
    /// for native square `<img>` `blob:` display; oversized, padded, or animated
    /// (GIF/WebP/APNG) emoji queue an asynchronous browser-side re-encode
    /// (`OsRequest::DownscaleAvatar`) matching `on_avatar_bytes`.
    pub fn on_emote_bytes(
        &mut self,
        url: &str,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    ) {
        let Some(small) = self.emotes.get_mut(url) else {
            return;
        };
        if !matches!(small.state, SmallState::Loading { .. }) {
            return;
        }
        if bytes.is_empty()
            || bytes.len() > BROWSER_EMOTE_BYTES
            || original.0 == 0
            || original.1 == 0
        {
            small.fail();
            return;
        }
        if needs_browser_avatar_reencode(&bytes, mime, original) {
            let rescale_id = self.next_bitmap_id;
            self.next_bitmap_id = self.next_bitmap_id.wrapping_add(1).max(1);
            small.state = SmallState::Loading {
                since: Instant::now(),
            };
            self.pending_emote_rescales
                .retain(|_, pending_url| pending_url != url);
            self.pending_emote_rescales
                .insert(rescale_id, url.to_owned());
            self.bitmap_requests.push(OsRequest::DownscaleAvatar {
                id: rescale_id,
                bytes,
                mime,
                original,
                crop: false,
            });
            return;
        }
        small.failures = 0;
        small.timeouts = 0;
        let id = self.next_avatar_id;
        self.next_avatar_id = self.next_avatar_id.wrapping_add(1).max(1);
        small.state = SmallState::BrowserReady { id };
        small.used = self.frame;
        self.insert_browser_emote(id, BrowserAvatar { bytes, mime });
        self.evict_emotes();
        self.emote_rev += 1;
    }

    fn finish_browser_emote_scale(
        &mut self,
        url: &str,
        result: Result<(Vec<u8>, &'static str), AvatarScaleError>,
    ) -> bool {
        let Some(small) = self.emotes.get_mut(url) else {
            return false;
        };
        if !matches!(small.state, SmallState::Loading { .. }) {
            return false;
        }
        match result {
            Ok((bytes, mime)) if !bytes.is_empty() && bytes.len() <= BROWSER_EMOTE_BYTES => {
                small.failures = 0;
                small.timeouts = 0;
                let id = self.next_avatar_id;
                self.next_avatar_id = self.next_avatar_id.wrapping_add(1).max(1);
                small.state = SmallState::BrowserReady { id };
                small.used = self.frame;
                self.insert_browser_emote(id, BrowserAvatar { bytes, mime });
                self.evict_emotes();
                self.emote_rev += 1;
                true
            }
            Err(AvatarScaleError::RetryLater) => {
                small.failures = small.failures.saturating_add(1);
                small.state = SmallState::RetryLater {
                    retry_at: Some(Instant::now() + browser_avatar_retry_wait(small.failures)),
                };
                true
            }
            Err(AvatarScaleError::TimedOut) => {
                small.timeouts = small.timeouts.saturating_add(1);
                small.failures = small.failures.saturating_add(1);
                if small.timeouts >= AVATAR_TIMEOUT_RETRIES_MAX {
                    small.fail();
                } else {
                    small.state = SmallState::RetryLater {
                        retry_at: Some(Instant::now() + browser_avatar_retry_wait(small.failures)),
                    };
                }
                true
            }
            Ok(_) | Err(AvatarScaleError::Failed) => {
                small.fail();
                true
            }
        }
    }

    /// Records a square custom emoji placement for the current browser frame.
    /// Returns `true` when the emote is ready, not covered, and not in retry cooldown.
    #[cfg(test)]
    pub fn place_emote(&mut self, url: &str, area: Rect, covered: bool) -> bool {
        self.place_emote_clipped(url, area, 0, area.height, covered)
    }

    /// Records a custom emoji placement for the current browser frame, preserving `skip`
    /// and `total_rows` so scrolled jumbo custom emoji clip cleanly via `#avatars` CSS.
    pub fn place_emote_clipped(
        &mut self,
        url: &str,
        area: Rect,
        skip: u16,
        total_rows: u16,
        covered: bool,
    ) -> bool {
        if !self.browser_emotes() || area.width == 0 || area.height == 0 {
            return false;
        }
        let frame = self.frame;
        let Some(small) = self.emotes.get_mut(url) else {
            return false;
        };
        small.used = frame;
        if covered {
            return false;
        }
        let SmallState::BrowserReady { id } = small.state else {
            return false;
        };
        if id == 0
            || !self.emote_bytes_by_id.contains_key(&id)
            || Self::retry_in_cooldown(&mut self.avatar_retries, id)
        {
            return false;
        }
        self.avatar_placements.push(AvatarPlacement {
            id,
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            skip,
            total_rows: total_rows.max(area.height),
            kind: AvatarKind::Emote,
        });
        self.avatar_guards.push(BrowserAvatarGuard::default());
        true
    }

    /// A custom emoji's picture ready to draw into `cells`, if it is there: two cells in
    /// a line of text, more for one drawn big. `covered` as for [`ImageStore::inline`].
    pub fn emote(&mut self, url: &str, cells: (u16, u16), covered: bool) -> Option<&mut Encoded> {
        if !self.is_kitty() {
            return None;
        }
        let graphics = self.graphics;
        let frame = self.frame;
        let missing = matches!(
            &self.emotes.get(url)?.state,
            SmallState::Ready { encoded, .. } if encoded.iter().all(|made| made.size != cells)
        );
        let id = if missing && !covered {
            self.fresh_id()
        } else {
            0
        };
        let small = self.emotes.get_mut(url)?;
        small.used = frame;
        let SmallState::Ready {
            pixels, encoded, ..
        } = &mut small.state
        else {
            return None;
        };
        if missing {
            if covered {
                return None;
            }
            encoded.extend(encode_emote(pixels, graphics, id, cells));
            // What was made counts too. This emoji stays: it is drawn in this frame.
            self.evict_emotes();
        }
        let SmallState::Ready { encoded, .. } = &mut self.emotes.get_mut(url)?.state else {
            return None;
        };
        encoded
            .iter_mut()
            .find(|made| made.size == cells)
            .filter(|encoded| encoded.shown || !covered)
    }

    pub fn sent_emote(&mut self, url: &str, cells: (u16, u16), x: u16, y: u16) {
        self.unverified
            .push((Target::Emote(url.to_owned(), cells), x, y));
    }

    /// Whether a custom emoji's data was painted over at this cell in the last frame,
    /// so that a copy drawn there must not carry it again.
    pub fn emote_painted_over(&self, x: u16, y: u16) -> bool {
        self.emotes_painted_over.contains(&(x, y))
    }

    /// Whether the frame just drawn has to be drawn again (see [`ImageStore::verify`]).
    pub fn take_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }

    /// Keeps the custom emoji pictures within their count and memory limits (decoded pixels
    /// plus encoded terminal output natively; compressed bytes in the browser), dropping
    /// those unseen for longest. One on its way stays for count caps, or more than
    /// [`EMOTE_IN_FLIGHT`] could be.
    fn evict_emotes(&mut self) {
        let is_browser = self.platform.is_browser();
        let limit = if is_browser {
            BROWSER_EMOTE_ENTRIES
        } else {
            EMOTE_ENTRIES
        };
        while self.emotes.len() > limit
            || if is_browser {
                self.emote_bytes_total > BROWSER_EMOTE_BYTES
            } else {
                self.emotes.values().map(Small::bytes).sum::<usize>() > EMOTE_BYTES
            }
        {
            let over_count = self.emotes.len() > limit;
            let oldest = self
                .emotes
                .iter()
                .filter(|(_, small)| small.used < self.frame)
                .filter(|(_, small)| {
                    if over_count {
                        !matches!(small.state, SmallState::Loading { .. })
                    } else if is_browser {
                        matches!(small.state, SmallState::BrowserReady { .. })
                    } else {
                        matches!(small.state, SmallState::Ready { .. })
                    }
                })
                .min_by_key(|(_, small)| small.used)
                .map(|(url, _)| url.clone());
            let Some(url) = oldest else { return };
            match self.emotes.remove(&url).map(|small| small.state) {
                Some(SmallState::Ready { encoded, .. }) => {
                    Self::discard(&mut self.garbage, encoded);
                    // Its lines show its name again.
                    self.emote_rev += 1;
                }
                Some(SmallState::BrowserReady { id }) => {
                    self.remove_browser_emote(id);
                    self.avatar_retries.remove(&id);
                    self.emote_rev += 1;
                }
                Some(SmallState::Loading { .. }) => {
                    self.pending_emote_rescales
                        .retain(|_, pending_url| pending_url != &url);
                }
                Some(SmallState::Failed { .. } | SmallState::RetryLater { .. }) | None => {}
            }
        }
    }

    /// The worker fetched (or failed to fetch) a picture.
    pub fn on_loaded(&mut self, key: &str, full: bool, result: Result<Decoded, String>) {
        if full {
            self.on_full_loaded(key, result);
            return;
        }
        // Not asked for (any more): nothing is waiting for it.
        if !matches!(
            self.entries.get(key),
            Some(Entry {
                state: State::Loading { .. },
                ..
            })
        ) {
            return;
        }
        self.layout_rev += 1;
        match result {
            Ok(decoded) => {
                self.note_moves(key, decoded.moves);
                self.busy_picture_retries.remove(key);
                self.learn(key, decoded.original);
                self.insert(
                    key,
                    State::Ready {
                        pixels: Some(decoded.pixels),
                        encoded: None,
                        bitmap_id: None,
                        bitmap_size: None,
                        sample_requested: false,
                    },
                );
            }
            Err(reason) => {
                if reason == crate::matrix::BUSY_DOWNLOAD {
                    self.busy_picture_retries.insert(
                        key.to_owned(),
                        Some(Instant::now() + BUSY_PICTURE_RETRY_DELAY),
                    );
                } else {
                    self.busy_picture_retries.remove(key);
                }
                self.insert(key, State::Failed(reason));
            }
        }
    }

    fn on_full_loaded(&mut self, key: &str, result: Result<Decoded, String>) {
        if !self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.info.key == key)
        {
            return;
        }
        let old_id = self.viewer.as_ref().and_then(|viewer| match viewer.state {
            ViewerState::Ready { bitmap_id, .. } => bitmap_id,
            ViewerState::Loading | ViewerState::Failed(_) => None,
        });
        if let Some(old_id) = old_id {
            self.release_bitmap_id(old_id);
        }
        if let Ok(decoded) = &result {
            self.note_moves(key, decoded.moves);
        }
        let Some(viewer) = self.viewer.as_mut() else {
            return;
        };
        match result {
            Ok(decoded) => {
                // On the terminal `full` always fetches the original file; in the browser
                // it may fetch a bounded server thumbnail, so preserve known original
                // dimensions when larger.
                #[cfg(not(target_family = "wasm"))]
                {
                    viewer.original = Some(decoded.original);
                }
                #[cfg(target_family = "wasm")]
                {
                    viewer.original = Some(match viewer.original {
                        Some(known)
                            if known.0 >= decoded.original.0 && known.1 >= decoded.original.1 =>
                        {
                            known
                        }
                        _ => decoded.original,
                    });
                }
                viewer.state = ViewerState::Ready {
                    pixels: Some(decoded.pixels.clone()),
                    bitmap_id: None,
                    bitmap_size: None,
                    sample_requested: false,
                };
                // A picture that failed between the messages gets a second chance.
                if matches!(
                    self.entries.get(key),
                    Some(Entry {
                        state: State::Failed(_),
                        ..
                    })
                ) {
                    #[cfg(not(target_family = "wasm"))]
                    let (width, height) = THUMBNAIL_PIXELS;
                    #[cfg(target_family = "wasm")]
                    let (width, height) = BROWSER_THUMBNAIL_PIXELS;
                    let small = Arc::new(decoded.pixels.thumbnail(width, height));
                    self.learn(key, decoded.original);
                    self.layout_rev += 1;
                    self.insert(
                        key,
                        State::Ready {
                            pixels: Some(small),
                            encoded: None,
                            bitmap_id: None,
                            bitmap_size: None,
                            sample_requested: false,
                        },
                    );
                }
            }
            Err(reason) => {
                viewer.state = ViewerState::Failed(reason);
            }
        }
    }

    /// Receives verified compressed image bytes from the browser worker and emits
    /// `OsRequest::DecodeImage` if the inline or viewer slot is still waiting for `(key, full)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors MatrixEvent::ImageBytes fields"
    )]
    pub fn on_image_bytes(
        &mut self,
        key: &str,
        full: bool,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
        target: (u32, u32),
        moves: bool,
        from_full: bool,
    ) {
        let waiting = if full {
            self.viewer
                .as_ref()
                .is_some_and(|v| v.info.key == key && matches!(v.state, ViewerState::Loading))
        } else {
            matches!(
                self.entries.get(key),
                Some(Entry {
                    state: State::Loading { .. },
                    ..
                })
            )
        };
        if !waiting {
            return;
        }
        let anim_id = if moves {
            self.note_moves(key, true);
            if !self.within_browser_anim_limit(bytes.len()) {
                self.note_browser_too_large(key);
                None
            } else if self.is_browser_anim_unplayable(key) {
                None
            } else {
                let aid = self.anim_id_for(key);
                if self.has_browser_anim_blob(aid) || self.is_browser_anim_no_room(aid) {
                    None
                } else {
                    self.begin_browser_anim_decode(aid);
                    Some(aid)
                }
            }
        } else {
            if from_full {
                self.note_still(key);
            }
            None
        };
        let id = self.next_bitmap_id;
        self.next_bitmap_id = self.next_bitmap_id.wrapping_add(1).max(1);
        self.pending_decodes.insert(
            id,
            PendingBrowserDecode {
                key: key.to_owned(),
                full,
                original,
                anim_id,
            },
        );
        self.bitmap_requests.push(OsRequest::DecodeImage {
            id,
            bytes,
            mime,
            original,
            target,
            anim_id,
        });
    }

    /// Handles the outcome of `OsRequest::DecodeImage` from the browser shell.
    /// Returns `true` when visible store state changed and a redraw is due.
    pub fn on_browser_image_decoded(
        &mut self,
        id: u64,
        result: Result<(u32, u32), String>,
    ) -> bool {
        let Some(pending) = self.pending_decodes.remove(&id) else {
            if result.is_ok() {
                self.released_bitmaps.push(id);
            }
            return false;
        };
        if let Some(aid) = pending.anim_id {
            self.end_browser_anim_decode(aid);
        }
        if pending.full {
            let waiting = self.viewer.as_ref().is_some_and(|v| {
                v.info.key == pending.key && matches!(v.state, ViewerState::Loading)
            });
            if !waiting {
                if result.is_ok() {
                    self.released_bitmaps.push(id);
                }
                return false;
            }
            match result {
                Ok(bitmap_size) => {
                    let reconciled = reconcile_oriented_size(pending.original, bitmap_size);
                    let need_sample = !self.browser_pictures();
                    let old_id = self.viewer.as_ref().and_then(|v| match v.state {
                        ViewerState::Ready { bitmap_id, .. } => bitmap_id,
                        ViewerState::Loading | ViewerState::Failed(_) => None,
                    });
                    if let Some(old_id) = old_id {
                        self.release_bitmap_id(old_id);
                    }
                    let Some(viewer) = self.viewer.as_mut() else {
                        self.release_bitmap_id(id);
                        return false;
                    };
                    viewer.original = Some(match viewer.original {
                        Some(known) if known.0 >= reconciled.0 && known.1 >= reconciled.1 => {
                            reconcile_oriented_size(known, bitmap_size)
                        }
                        _ => reconciled,
                    });
                    viewer.state = ViewerState::Ready {
                        pixels: None,
                        bitmap_id: Some(id),
                        bitmap_size: Some(bitmap_size),
                        sample_requested: need_sample,
                    };
                    if need_sample {
                        self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                            id,
                            max: browser_bitmap_target(true),
                        });
                    }
                    if matches!(
                        self.entries.get(&pending.key),
                        Some(Entry {
                            state: State::Failed(_),
                            ..
                        })
                    ) {
                        self.entries.remove(&pending.key);
                        self.layout_rev += 1;
                    }
                    true
                }
                Err(reason) => {
                    if let Some(viewer) = self.viewer.as_mut() {
                        viewer.state = ViewerState::Failed(reason);
                    }
                    true
                }
            }
        } else {
            let waiting = matches!(
                self.entries.get(&pending.key),
                Some(Entry {
                    state: State::Loading { .. },
                    ..
                })
            );
            if !waiting {
                if result.is_ok() {
                    self.released_bitmaps.push(id);
                }
                return false;
            }
            self.layout_rev += 1;
            match result {
                Ok(bitmap_size) => {
                    let reconciled = reconcile_oriented_size(pending.original, bitmap_size);
                    let need_sample = !self.browser_pictures();
                    self.learn(&pending.key, reconciled);
                    self.insert(
                        &pending.key,
                        State::Ready {
                            pixels: None,
                            encoded: None,
                            bitmap_id: Some(id),
                            bitmap_size: Some(bitmap_size),
                            sample_requested: need_sample,
                        },
                    );
                    if need_sample {
                        self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                            id,
                            max: browser_bitmap_target(false),
                        });
                    }
                    true
                }
                Err(reason) => {
                    self.insert(&pending.key, State::Failed(reason));
                    true
                }
            }
        }
    }

    /// Receives small sampled RGBA pixels from the shell (`OsRequest::SampleBitmapRgba`)
    /// for half-block rendering. Returns `true` when an active entry or viewer updated.
    pub fn on_browser_image_rgba(
        &mut self,
        id: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    ) -> bool {
        let valid_img =
            (width > 0 && height > 0 && !DecodeLimits::BROWSER.exceeds_dimensions(width, height))
                .then(|| RgbaImage::from_raw(width, height, rgba))
                .flatten()
                .map(|img| Arc::new(DynamicImage::ImageRgba8(img)));

        // In halfblocks mode (`!browser_pictures`), the browser `ImageBitmap` was only
        // decoded so it could be sampled into RGBA; release it immediately once sampled
        // so bitmaps do not stay pinned in GPU/browser memory.
        let release_bitmap = !self.browser_pictures();
        if let Some(viewer) = self.viewer.as_mut()
            && let ViewerState::Ready {
                pixels,
                bitmap_id,
                bitmap_size,
                ..
            } = &mut viewer.state
            && *bitmap_id == Some(id)
        {
            let Some(arc) = valid_img else {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
                viewer.state = ViewerState::Failed("could not be loaded".to_owned());
                return true;
            };
            *pixels = Some(Arc::clone(&arc));
            if release_bitmap {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
            }
            viewer.encoded = None;
            let key = viewer.info.key.clone();
            let orig = viewer.original.unwrap_or((width, height));
            if matches!(
                self.entries.get(&key),
                Some(Entry {
                    state: State::Failed(_),
                    ..
                })
            ) {
                let small =
                    Arc::new(arc.thumbnail(BROWSER_THUMBNAIL_PIXELS.0, BROWSER_THUMBNAIL_PIXELS.1));
                self.learn(&key, orig);
                self.layout_rev += 1;
                self.insert(
                    &key,
                    State::Ready {
                        pixels: Some(small),
                        encoded: None,
                        bitmap_id: None,
                        bitmap_size: None,
                        sample_requested: false,
                    },
                );
            }
            return true;
        }

        let matched_key = self
            .entries
            .iter()
            .find_map(|(key, entry)| match &entry.state {
                State::Ready {
                    bitmap_id: Some(eid),
                    ..
                } if *eid == id => Some(key.clone()),
                State::Loading { .. } | State::Failed(_) | State::Ready { .. } => None,
            });
        let Some(key) = matched_key else {
            return false;
        };
        let Some(arc) = valid_img else {
            self.layout_rev += 1;
            self.insert(&key, State::Failed("could not be loaded".to_owned()));
            return true;
        };
        if let Some(Entry {
            state:
                State::Ready {
                    pixels,
                    encoded,
                    bitmap_id,
                    bitmap_size,
                    ..
                },
            ..
        }) = self.entries.get_mut(&key)
        {
            Self::discard(&mut self.garbage, encoded.take());
            *pixels = Some(arc);
            if release_bitmap {
                *bitmap_id = None;
                *bitmap_size = None;
                self.released_bitmaps.push(id);
            }
            self.evict();
            return true;
        }
        false
    }

    /// Drains pending `DecodeImage`, `SampleBitmapRgba`, and `ReleaseImages` requests for
    /// the browser shell.
    pub fn take_os_requests(&mut self) -> Vec<OsRequest> {
        let mut out = std::mem::take(&mut self.bitmap_requests);
        if !self.released_bitmaps.is_empty() {
            out.push(OsRequest::ReleaseImages(std::mem::take(
                &mut self.released_bitmaps,
            )));
        }
        out
    }

    /// Why the picture of a message could not be loaded, if it could not.
    #[cfg(test)]
    pub fn failure(&self, key: &str) -> Option<&str> {
        match &self.entries.get(key)?.state {
            State::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    pub fn is_loading(&self, key: &str) -> bool {
        let browser_pics = self.browser_pictures();
        matches!(
            self.entries.get(key),
            Some(Entry {
                state: State::Loading { .. }
                    | State::Ready {
                        pixels: None,
                        bitmap_id: Some(_),
                        sample_requested: true,
                        ..
                    },
                ..
            })
        ) || (!browser_pics
            && matches!(
                self.entries.get(key),
                Some(Entry {
                    state: State::Ready {
                        pixels: None,
                        bitmap_id: Some(_),
                        ..
                    },
                    ..
                })
            ))
    }

    /// The picture ready to draw at `size` cells, encoding it first if need be.
    /// `covered`: something may be drawn on top in this frame, so nothing new may be
    /// transmitted now (see [`Encoded::shown`]).
    pub fn inline(&mut self, key: &str, size: (u16, u16), covered: bool) -> Option<&mut Encoded> {
        let graphics = self.graphics;
        let hold = covered && self.is_kitty();
        let frame = self.frame;
        let (stale, need_sample) = match &self.entries.get(key)?.state {
            State::Ready {
                pixels: Some(_),
                encoded,
                ..
            } => (encoded.as_ref().is_none_or(|e| e.size != size), None),
            State::Ready {
                pixels: None,
                bitmap_id: Some(id),
                sample_requested,
                ..
            } => (false, (!*sample_requested).then_some(*id)),
            State::Ready { pixels: None, .. } | State::Loading { .. } | State::Failed(_) => {
                return None;
            }
        };
        if let Some(bmp_id) = need_sample {
            if let Some(entry) = self.entries.get_mut(key) {
                entry.used = frame;
                if let State::Ready {
                    sample_requested, ..
                } = &mut entry.state
                {
                    *sample_requested = true;
                }
            }
            self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                id: bmp_id,
                max: browser_bitmap_target(false),
            });
            return None;
        }
        let id = if stale && !hold { self.fresh_id() } else { 0 };
        let entry = self.entries.get_mut(key)?;
        entry.used = frame;
        if stale {
            if hold {
                return None;
            }
            if self
                .encode_budget
                .is_some_and(|limit| self.encoded_this_frame >= limit)
            {
                // Budget spent for this frame: keep the placeholder for now and ask the
                // shell for another frame so remaining pictures fill in progressively.
                self.redraw = true;
                return None;
            }
            if let State::Ready {
                pixels: Some(pixels),
                encoded,
                ..
            } = &mut entry.state
            {
                Self::discard(&mut self.garbage, encoded.take());
                *encoded = encode(pixels, size, graphics, id);
                self.encoded_this_frame += 1;
            }
            // The encoding counts towards the cache's size. This picture stays: it
            // was used in this frame.
            self.evict();
        }
        match &mut self.entries.get_mut(key)?.state {
            State::Ready {
                pixels: Some(_),
                encoded,
                ..
            } => encoded.as_mut().filter(|encoded| encoded.shown || !hold),
            State::Ready { pixels: None, .. } | State::Loading { .. } | State::Failed(_) => None,
        }
    }

    /// Remembers that a picture was drawn into `area`, without its first `skip` rows.
    /// `kitty_id`: its [`Encoded::kitty_id`].
    pub fn drew(&mut self, area: Rect, skip: u16, kitty_id: Option<u32>) {
        let cells = kitty_id.map(|id| KittyCells { area, skip, id });
        self.kitty_cells.extend(cells);
    }

    /// Called with the finished frame: a kitty picture goes on to the right of whatever
    /// is drawn over it.
    pub fn name_parts(&mut self, buffer: &mut Buffer) {
        for cells in self.kitty_cells.drain(..) {
            cells.name_parts(buffer);
        }
    }

    /// Remembers that an untransmitted picture was put into the frame at this cell.
    pub fn sent_inline(&mut self, key: &str, x: u16, y: u16) {
        self.unverified.push((Target::Inline(key.to_owned()), x, y));
    }

    pub fn sent_viewer(&mut self, x: u16, y: u16) {
        self.unverified.push((Target::Viewer, x, y));
    }

    /// Called with the finished frame: checks that every transmission is still in the
    /// cell it was put into. One that was painted over never reaches the terminal, so
    /// that picture is encoded again for the next frame.
    ///
    /// Only that one cell matters: the transmission is the whole picture, and the
    /// other cells are plain placeholders that may be covered freely (what is right of
    /// it is the business of [`Self::name_parts`]). Whatever is drawn
    /// over the timeline later in a frame either sets `covered` (popups, the viewer,
    /// the timeline's pills and the completion popup), which holds new transmissions
    /// back, or is caught here.
    ///
    /// A custom emoji is often on screen more than once, the other copies referring to
    /// the one that carries the data. When that one is painted over, they would stay
    /// empty: the frame is drawn again, and no copy in that cell carries the data then.
    /// The cells are forgotten with the first frame that loses no custom emoji's data:
    /// by then it has arrived with another copy, if one is on screen, and a copy under
    /// whatever is drawn over it only refers to that.
    pub fn verify(&mut self, intact: impl Fn(u16, u16) -> bool) {
        let mut emote_lost = false;
        for (target, x, y) in std::mem::take(&mut self.unverified) {
            // Whether the terminal got it.
            let kept = intact(x, y);
            match &target {
                Target::Inline(key) => {
                    if let Some(Entry {
                        state: State::Ready { encoded, .. },
                        ..
                    }) = self.entries.get_mut(key)
                    {
                        Self::settle(&mut self.garbage, encoded, kept);
                    }
                }
                Target::Viewer => {
                    if let Some(viewer) = self.viewer.as_mut() {
                        Self::settle(&mut self.garbage, &mut viewer.encoded, kept);
                    }
                }
                Target::Avatar(url, cells) => {
                    if let Some(Small {
                        state: SmallState::Ready { encoded, .. },
                        ..
                    }) = self.avatars.get_mut(url)
                    {
                        Self::settle_one(&mut self.garbage, encoded, *cells, kept);
                    }
                }
                Target::Emote(url, cells) => {
                    if let Some(Small {
                        state: SmallState::Ready { encoded, .. },
                        ..
                    }) = self.emotes.get_mut(url)
                    {
                        Self::settle_one(&mut self.garbage, encoded, *cells, kept);
                        if !kept {
                            emote_lost = true;
                            self.emotes_painted_over.push((x, y));
                        }
                    }
                }
            }
        }
        if emote_lost {
            self.redraw = true;
        } else {
            self.emotes_painted_over.clear();
        }
        self.settle_motions();
    }

    /// After a frame: the terminal has `encoded` if its transmission was `kept`;
    /// otherwise it never got it, and it is made again when next drawn.
    fn settle(garbage: &mut Vec<u32>, encoded: &mut Option<Encoded>, kept: bool) {
        if !kept {
            Self::discard(garbage, encoded.take());
        } else if let Some(encoded) = encoded {
            encoded.shown = true;
        }
    }

    /// [`ImageStore::settle`] for the one of a small picture's encodings that is made
    /// for `cells`.
    fn settle_one(
        garbage: &mut Vec<u32>,
        encoded: &mut Vec<Encoded>,
        cells: (u16, u16),
        kept: bool,
    ) {
        let Some(at) = encoded.iter().position(|encoded| encoded.size == cells) else {
            return;
        };
        if kept {
            if let Some(encoded) = encoded.get_mut(at) {
                encoded.shown = true;
            }
        } else {
            Self::discard(garbage, Some(encoded.remove(at)));
        }
    }

    /// The terminal lost what it was sent (it was cleared or resized): everything is
    /// transmitted again when it is next drawn.
    pub fn forget_encoded(&mut self) {
        for entry in self.entries.values_mut() {
            if let State::Ready { encoded, .. } = &mut entry.state {
                Self::discard(&mut self.garbage, encoded.take());
            }
        }
        for small in self.avatars.values_mut().chain(self.emotes.values_mut()) {
            if let SmallState::Ready { encoded, .. } = &mut small.state {
                Self::discard(&mut self.garbage, std::mem::take(encoded));
            }
        }
        if let Some(viewer) = &mut self.viewer {
            Self::discard(&mut self.garbage, viewer.encoded.take());
            // An encoding still under way is not to be used when it arrives.
            viewer.encoding_stale = viewer.encoding.is_some();
        }
    }

    /// Escape sequences that make the terminal free the pictures no longer needed
    /// (`all`: every picture, when quitting). Empty unless the kitty protocol is used.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn cleanup_sequence(&mut self, all: bool) -> String {
        if all {
            self.forget_encoded();
            self.settle_motions();
        }
        let ids = std::mem::take(&mut self.garbage);
        if !self.is_kitty() {
            return String::new();
        }
        ids.iter()
            .map(|id| format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"))
            .collect()
    }

    // ----- viewer --------------------------------------------------------------------

    /// The picture the viewer is showing.
    pub fn viewer_info(&self) -> Option<&ImageInfo> {
        self.viewer.as_ref().map(|viewer| &viewer.info)
    }

    pub fn viewer_open(&self) -> bool {
        self.viewer.is_some()
    }

    /// Monotonic generation of the currently open viewer entry, or `None` when closed.
    pub fn viewer_generation(&self) -> Option<u64> {
        self.viewer.is_some().then_some(self.viewer_seq)
    }

    /// Opens the full-window view and asks for the whole file.
    pub fn open_viewer(&mut self, info: &ImageInfo) {
        self.close_viewer();
        self.viewer_seq = self.viewer_seq.wrapping_add(1).max(1);
        self.playing.clear_browser_anim_for_viewer(&info.key);
        let mut viewer = Viewer {
            info: info.clone(),
            state: ViewerState::Loading,
            original: info.dimensions,
            encoded: None,
            encoding: None,
            encoding_stale: false,
        };
        if let Some(reason) = browser_skip_download_reason(self.platform, info) {
            viewer.state = ViewerState::Failed(reason.to_owned());
            self.viewer = Some(viewer);
            return;
        }
        match &info.source {
            ImageSource::Demo => {
                #[cfg(target_family = "wasm")]
                if self.browser_pictures() && info.key == crate::model::DEMO_ANIMATION {
                    let bytes = super::demo::demo_animation(&info.key);
                    if !bytes.is_empty() {
                        viewer.original = Some((240, 160));
                        self.viewer = Some(viewer);
                        self.on_image_bytes(
                            &info.key,
                            true,
                            bytes,
                            "image/gif",
                            (240, 160),
                            (240, 160),
                            true,
                            true,
                        );
                        return;
                    }
                }
                // The demo picture is drawn at any size; natively make it worth a large
                // window, while in the browser half-blocks need far fewer pixels.
                #[cfg(not(target_family = "wasm"))]
                let size = (1280, 720);
                #[cfg(target_family = "wasm")]
                let size = (320, 180);
                viewer.state = ViewerState::Ready {
                    pixels: Some(Arc::new(demo_still(&info.key, size))),
                    bitmap_id: None,
                    bitmap_size: None,
                    sample_requested: false,
                };
                viewer.original =
                    Some(super::demo_animation_pixels(&info.key).unwrap_or((1280, 720)));
            }
            ImageSource::Matrix(media) => self.requests.push(Request {
                key: info.key.clone(),
                media: media.clone(),
                size: info.size,
                full: true,
                max_pixels: self
                    .platform
                    .is_browser()
                    .then(|| self.browser_decode_target(true)),
            }),
        }
        self.viewer = Some(viewer);
    }

    /// Opens the full-window view for something without a picture to load (a video
    /// without a still picture): it shows its name and `why`.
    pub fn open_viewer_without_picture(&mut self, info: &ImageInfo, why: &str) {
        self.close_viewer();
        self.viewer_seq = self.viewer_seq.wrapping_add(1).max(1);
        self.viewer = Some(Viewer {
            info: info.clone(),
            state: ViewerState::Failed(why.to_owned()),
            original: None,
            encoded: None,
            encoding: None,
            encoding_stale: false,
        });
    }

    pub fn close_viewer(&mut self) {
        if let Some(viewer) = self.viewer.take() {
            Self::discard(&mut self.garbage, viewer.encoded);
            if let ViewerState::Ready {
                bitmap_id: Some(id),
                ..
            } = viewer.state
            {
                self.release_bitmap_id(id);
            }
        }
        let cancelled: Vec<u64> = self
            .pending_decodes
            .iter()
            .filter_map(|(&id, p)| p.full.then_some(id))
            .collect();
        for id in cancelled {
            self.pending_decodes.remove(&id);
            self.release_bitmap_id(id);
        }
    }

    /// The pixel size of the picture in the viewer, once it is loaded.
    /// In the browser, half-block cells need far fewer source pixels than kitty graphics,
    /// so we size the viewer to the picture's original dimensions rather than the smaller
    /// decoded thumbnail buffer.
    pub fn viewer_pixels(&self) -> Option<(u32, u32)> {
        let viewer = self.viewer.as_ref()?;
        match &viewer.state {
            #[cfg(not(target_family = "wasm"))]
            ViewerState::Ready {
                pixels: Some(pixels),
                ..
            } => Some((pixels.width(), pixels.height())),
            #[cfg(not(target_family = "wasm"))]
            ViewerState::Ready {
                pixels: None,
                bitmap_size,
                ..
            } => viewer.original.or(*bitmap_size),
            #[cfg(target_family = "wasm")]
            ViewerState::Ready {
                pixels,
                bitmap_size,
                ..
            } => viewer
                .original
                .or(*bitmap_size)
                .or_else(|| pixels.as_ref().map(|p| (p.width(), p.height()))),
            ViewerState::Loading | ViewerState::Failed(_) => None,
        }
    }

    /// What the viewer shows at `size` cells. Starts the encoding for that size if it
    /// is missing; `covered` as for [`ImageStore::inline`].
    pub fn viewer_content(&mut self, size: (u16, u16), covered: bool) -> ViewerContent<'_> {
        let graphics = self.graphics;
        let hold = covered && self.is_kitty();
        let (needs_encoding, need_sample) = match self.viewer.as_ref() {
            Some(Viewer {
                state:
                    ViewerState::Ready {
                        pixels: Some(_), ..
                    },
                encoded,
                encoding,
                ..
            }) => {
                // One encoding at a time: while a window is dragged through many
                // sizes, the next starts when the running one is done.
                (
                    encoded.as_ref().is_none_or(|e| e.size != size) && encoding.is_none() && !hold,
                    None,
                )
            }
            Some(Viewer {
                state:
                    ViewerState::Ready {
                        pixels: None,
                        bitmap_id: Some(id),
                        sample_requested,
                        ..
                    },
                ..
            }) => (false, (!*sample_requested).then_some(*id)),
            _ => (false, None),
        };
        if let Some(bmp_id) = need_sample {
            if let Some(Viewer {
                state:
                    ViewerState::Ready {
                        sample_requested, ..
                    },
                ..
            }) = self.viewer.as_mut()
            {
                *sample_requested = true;
            }
            self.bitmap_requests.push(OsRequest::SampleBitmapRgba {
                id: bmp_id,
                max: browser_bitmap_target(true),
            });
            return ViewerContent::Preparing;
        }
        let id = if needs_encoding { self.fresh_id() } else { 0 };
        #[cfg(any(not(target_family = "wasm"), test))]
        let encoder = self.encoder.clone();
        let Some(viewer) = self.viewer.as_mut() else {
            return ViewerContent::Loading;
        };
        let ready_pixels = match &viewer.state {
            ViewerState::Ready { pixels, .. } => pixels.clone(),
            ViewerState::Loading | ViewerState::Failed(_) => None,
        };
        if let Some(pixels) = ready_pixels
            && needs_encoding
        {
            Self::discard(&mut self.garbage, viewer.encoded.take());
            #[cfg(any(not(target_family = "wasm"), test))]
            match encoder {
                Some(sender) => {
                    viewer.encoding = Some(size);
                    let key = viewer.info.key.clone();
                    spawn_viewer_encode(sender, key, size, move || {
                        encode(&pixels, size, graphics, id)
                    });
                }
                None => {
                    viewer.encoded = encode(&pixels, size, graphics, id);
                    if viewer.encoded.is_none() {
                        viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                    }
                }
            }
            // No thread to encode on in the browser: encode half blocks in place.
            #[cfg(all(target_family = "wasm", not(test)))]
            {
                viewer.encoded = encode(&pixels, size, graphics, id);
                if viewer.encoded.is_none() {
                    viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                }
            }
        }
        match &viewer.state {
            ViewerState::Loading => return ViewerContent::Loading,
            ViewerState::Failed(reason) => return ViewerContent::Failed(reason),
            ViewerState::Ready { .. } => {}
        }
        match viewer.encoded.as_mut() {
            Some(encoded) if encoded.size == size && (encoded.shown || !hold) => {
                ViewerContent::Ready(encoded)
            }
            _ => ViewerContent::Preparing,
        }
    }

    /// An encoding for the viewer (or a demo's animation) arrived from its thread. Returns
    /// what [`ImageStore::on_animation`] does.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub fn on_encoded(&mut self, done: EncodeDone) -> Option<super::Refused> {
        match done {
            EncodeDone::Viewer { key, size, encoded } => {
                self.on_viewer_encoded(&key, size, encoded);
                None
            }
            EncodeDone::Animation {
                key,
                viewer,
                job,
                result,
            } => self.on_animation(&key, viewer, job, result),
        }
    }

    #[cfg(any(not(target_family = "wasm"), test))]
    fn on_viewer_encoded(&mut self, key: &str, size: (u16, u16), made: Option<Encoded>) {
        match self.viewer.as_mut() {
            Some(viewer) if viewer.info.key == key && viewer.encoding == Some(size) => {
                viewer.encoding = None;
                if std::mem::take(&mut viewer.encoding_stale) {
                    // Made before the terminal forgot its pictures; the next draw
                    // starts over.
                    Self::discard(&mut self.garbage, made);
                    return;
                }
                Self::discard(&mut self.garbage, viewer.encoded.take());
                viewer.encoded = made;
                if viewer.encoded.is_none() {
                    viewer.state = ViewerState::Failed("could not be prepared".to_owned());
                }
            }
            // For a viewer that is closed by now.
            _ => Self::discard(&mut self.garbage, made),
        }
    }
}

/// Runs a viewer image-encoding job on its own OS thread with
/// [`crate::crash::catch_unwind_sync`] so a panic inside image encoding never wedges
/// `Viewer::encoding` in `"Preparing…"` or pollutes `WORKER_PANIC_SLOT`.
#[cfg(any(not(target_family = "wasm"), test))]
fn spawn_viewer_encode(
    sender: tokio::sync::mpsc::UnboundedSender<EncodeDone>,
    key: String,
    size: (u16, u16),
    work: impl FnOnce() -> Option<Encoded> + Send + 'static,
) {
    std::thread::spawn(move || {
        let encoded = match crate::crash::catch_unwind_sync(work) {
            Ok(encoded) => encoded,
            Err(_) => {
                tracing::warn!("viewer image encoder panicked");
                None
            }
        };
        let _ = sender.send(EncodeDone::Viewer { key, size, encoded });
    });
}

/// Reconciles header-derived `original` dimensions with the decoded `bitmap_size`
/// returned by `createImageBitmap`: if non-square aspect orientations disagree (e.g. an
/// EXIF-rotated WebP or HEIC whose orientation wasn't parsed in Rust), swaps `original`.
pub fn reconcile_oriented_size(original: (u32, u32), bitmap_size: (u32, u32)) -> (u32, u32) {
    let (ow, oh) = original;
    let (bw, bh) = bitmap_size;
    if (ow > oh && bw < bh) || (ow < oh && bw > bh) {
        (oh, ow)
    } else {
        (ow, oh)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(ImageStore {
    graphics,
    entries,
    learned,
    requests,
    frame,
    layout_rev,
    viewer,
    viewer_seq,
    spinner,
    animating,
    unverified,
    kitty_cells,
    garbage,
    next_id,
    #[cfg(any(not(target_family = "wasm"), test))]
    encoder,
    avatars,
    avatar_requests,
    next_avatar_id,
    avatar_bytes_by_id,
    avatar_bytes_total,
    pending_avatar_rescales,
    avatar_placements,
    avatar_guards,
    avatar_retries,
    browser_avatars_enabled,
    picture_placements,
    picture_guards,
    picture_retries,
    browser_pictures_enabled,
    browser_metrics,
    emotes,
    emote_requests,
    emote_bytes_by_id,
    emote_bytes_total,
    pending_emote_rescales,
    emote_rev,
    emotes_painted_over,
    redraw,
    encode_budget,
    encoded_this_frame,
    platform,
    next_bitmap_id,
    pending_decodes,
    released_bitmaps,
    busy_picture_retries,
    bitmap_requests,
    previews,
    playing,
});

#[cfg(test)]
mod tests;
