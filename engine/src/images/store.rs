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
mod tests {
    use super::*;
    use crate::images::EMOTE_CELLS;
    use crate::images::decode_avatar;
    use crate::images::testing::*;
    use std::io::Cursor;

    #[test]
    fn a_sticker_gets_less_room_than_a_photo() {
        let store = ImageStore::new(Graphics::halfblocks());
        let mut sticker = remote_image("mxc://x/sticker", Some((512, 512)));
        let photo = sticker.clone();
        sticker.sticker = true;
        assert_eq!(store.slot(&photo, 80), Slot::Cells(24, 12));
        assert_eq!(store.slot(&sticker, 80), Slot::Cells(14, 7));
        // A small one is not blown up.
        sticker.dimensions = Some((64, 64));
        assert_eq!(store.slot(&sticker, 80), Slot::Cells(7, 4));
        // One that does not say its size: the box of a sticker, not of a photo.
        sticker.dimensions = None;
        assert_eq!(store.slot(&sticker, 80), Slot::Cells(18, 7));
        // A narrow pane bounds it like every picture.
        assert_eq!(store.slot(&sticker, 10), Slot::Cells(10, 3));
        // One that claims an absurd shape still takes at least one cell and at most
        // the box.
        sticker.dimensions = Some((100_000, 1));
        assert_eq!(store.slot(&sticker, 80), Slot::Cells(18, 1));
        sticker.dimensions = Some((1, 100_000));
        assert_eq!(store.slot(&sticker, 80), Slot::Cells(1, 7));
    }

    #[test]
    fn room_pictures_are_cut_to_fill_their_cells() {
        // The part of the picture with the shape of the cells, as large as possible.
        assert_eq!(cover_crop((96, 96), (20, 20)), (96, 96));
        assert_eq!(cover_crop((96, 96), (16, 20)), (76, 96));
        assert_eq!(cover_crop((96, 96), (24, 20)), (96, 80));
        assert_eq!(cover_crop((200, 50), (20, 20)), (50, 50));
        assert_eq!(cover_crop((0, 0), (0, 0)), (1, 1));

        // Any shape of file becomes a square of the kept size, cut from the middle.
        let mut wide = Vec::new();
        crate::images::demo_picture(400, 100)
            .write_to(&mut Cursor::new(&mut wide), image::ImageFormat::Png)
            .unwrap();
        let avatar = decode_avatar(&wide).unwrap();
        assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (96, 96));
        assert_eq!(avatar.original, (400, 100));
        // A small one is not blown up.
        let mut small = Vec::new();
        crate::images::demo_picture(30, 40)
            .write_to(&mut Cursor::new(&mut small), image::ImageFormat::Png)
            .unwrap();
        let avatar = decode_avatar(&small).unwrap();
        assert_eq!((avatar.pixels.width(), avatar.pixels.height()), (30, 30));
        assert!(decode_avatar(b"junk").is_err());

        // Encoded for two cells at this font: 2x10 by 20 pixels.
        let encoded = encode_avatar(&avatar.pixels, kitty(), 7, (2, 1)).unwrap();
        assert_eq!(encoded.size, (2, 1));
        assert!(encode_avatar(&avatar.pixels, Graphics::halfblocks(), 7, (2, 1)).is_none());
    }

    #[test]
    fn room_pictures_have_their_own_limit() {
        let mut store = ImageStore::new(kitty());
        for n in 0..AVATAR_ENTRIES + 50 {
            store.begin_frame();
            let url = format!("mxc://x/{n}");
            assert!(store.avatar(&url, (2, 1), false).is_none());
            store.on_avatar(&url, Ok(decoded(96, 96)));
            assert!(store.avatar(&url, (2, 1), false).is_some());
        }
        assert_eq!(store.avatars.len(), AVATAR_ENTRIES);
        // The oldest are gone, their copies in the terminal are freed, and the
        // pictures in messages are not touched by any of it.
        assert!(!store.avatars.contains_key("mxc://x/0"));
        assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 50);
        assert!(store.entries.is_empty());
        assert_eq!(store.take_avatar_requests().len(), AVATAR_ENTRIES + 50);
    }

    #[test]
    fn a_room_picture_is_made_for_each_size_it_is_drawn_at_and_kept() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://x/face";
        let delete = |id: Option<u32>| format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", id.unwrap());
        store.begin_frame();
        assert!(store.avatar(url, (2, 1), false).is_none());
        store.on_avatar(url, Ok(decoded(96, 96)));

        // Two cells by one in most places, four by two in the room list with room
        // previews: each has its own, made for its cells.
        let small = store.avatar(url, (2, 1), false).unwrap();
        assert_eq!(small.size, (2, 1));
        let small = small.kitty_id;
        let large = store.avatar(url, (4, 2), false).unwrap();
        assert_eq!(large.size, (4, 2));
        let large = large.kitty_id;
        assert_ne!(small, large);

        // Drawn at the one and the other in turn, as a narrow window going between
        // the room list and the chat does: neither is made again.
        for _ in 0..3 {
            store.begin_frame();
            assert_eq!(store.avatar(url, (4, 2), false).unwrap().kitty_id, large);
            store.begin_frame();
            assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
        }
        assert!(store.cleanup_sequence(false).is_empty());

        // A transmission that was painted over costs only the size it was for.
        store.sent_avatar(url, (4, 2), 3, 4);
        store.verify(|_, _| false);
        assert_eq!(store.cleanup_sequence(false), delete(large));
        assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
        let large = store.avatar(url, (4, 2), false).unwrap().kitty_id;

        // Three sizes are kept; a fourth pushes out the one drawn at longest ago, once
        // neither this frame nor the one before drew it.
        store.begin_frame();
        store.avatar(url, (3, 1), false).unwrap();
        store.avatar(url, (2, 1), false).unwrap();
        store.avatar(url, (3, 1), false).unwrap();
        assert!(store.cleanup_sequence(false).is_empty());
        store.begin_frame();
        store.avatar(url, (6, 3), false).unwrap();
        assert_eq!(store.cleanup_sequence(false), delete(large));
        assert_eq!(store.avatar(url, (2, 1), false).unwrap().kitty_id, small);
    }

    #[test]
    fn a_room_picture_on_the_screen_is_not_pushed_out_by_another_size() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://x/face";
        let delete = |id: Option<u32>| format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", id.unwrap());
        store.begin_frame();
        assert!(store.avatar(url, (2, 1), false).is_none());
        store.on_avatar(url, Ok(decoded(96, 96)));

        // Four sizes in one frame, one more than are kept: all four are on the
        // screen, so none is deleted, and each keeps the one made for it.
        store.begin_frame();
        let sizes = [(2, 1), (4, 2), (3, 1), (6, 3)];
        let ids: Vec<_> = sizes
            .iter()
            .map(|&cells| store.avatar(url, cells, false).unwrap().kitty_id)
            .collect();
        for (&cells, &id) in sizes.iter().zip(&ids) {
            assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
        }
        assert!(store.cleanup_sequence(false).is_empty());

        // The next frames draw all four again: none is made, sent or deleted again,
        // though the first drawn in a frame finds the others drawn in the last.
        for _ in 0..3 {
            store.begin_frame();
            for (&cells, &id) in sizes.iter().zip(&ids) {
                assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
            }
            assert!(store.cleanup_sequence(false).is_empty());
        }

        // A frame that draws fewer keeps the others, which the frame before drew; in
        // the frame after, the one drawn at longest ago goes.
        store.begin_frame();
        store.avatar(url, (6, 3), false).unwrap();
        assert!(store.cleanup_sequence(false).is_empty());
        store.begin_frame();
        store.avatar(url, (6, 3), false).unwrap();
        assert_eq!(store.cleanup_sequence(false), delete(ids[0]));
        for (&cells, &id) in sizes.iter().zip(&ids).skip(1) {
            assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
        }
        assert!(store.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn a_size_of_a_room_picture_that_cannot_be_made_pushes_out_none() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://x/face";
        store.begin_frame();
        assert!(store.avatar(url, (2, 1), false).is_none());
        store.on_avatar(url, Ok(decoded(96, 96)));
        let sizes = [(2, 1), (4, 2), (3, 1)];
        let ids: Vec<_> = sizes
            .iter()
            .map(|&cells| store.avatar(url, cells, false).unwrap().kitty_id)
            .collect();

        // As many sizes as are kept, and in a later frame one that is not made (no
        // cells at all): none of the three is deleted for it.
        store.begin_frame();
        assert!(store.avatar(url, (0, 1), false).is_none());
        assert!(store.cleanup_sequence(false).is_empty());
        for (&cells, &id) in sizes.iter().zip(&ids) {
            assert_eq!(store.avatar(url, cells, false).unwrap().kitty_id, id);
        }
        assert!(store.cleanup_sequence(false).is_empty());
    }

    #[test]
    fn remembered_sizes_are_bounded() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let kept = remote_image("mxc://x/kept", None);
        store.begin_frame();
        store.request(&kept);
        store.on_loaded(&kept.key, false, Ok(decoded(20, 10)));
        for n in 0..LEARNED_ENTRIES + 10 {
            store.learn(&format!("mxc://x/{n}"), (1, 1));
        }
        assert!(store.learned.len() <= LEARNED_ENTRIES);
        // What is still in the cache keeps its size.
        assert_eq!(store.learned.get(&kept.key), Some(&(20, 10)));
    }

    #[test]
    fn a_dragged_window_starts_one_viewer_encoding_at_a_time() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        store.set_encoder(sender);
        let image = remote_image("mxc://x/a", Some((2000, 1000)));
        store.open_viewer(&image);
        store.on_loaded(&image.key, true, Ok(decoded(400, 200)));
        // Many sizes in a row while the first encoding is still running.
        for cols in 20..40 {
            assert!(matches!(
                store.viewer_content((cols, 10), false),
                ViewerContent::Preparing
            ));
        }
        let first = receiver.blocking_recv().unwrap();
        assert!(matches!(&first, EncodeDone::Viewer { size: (20, 10), .. }));
        // Nothing else was started.
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(receiver.try_recv().is_err());
        store.on_encoded(first);
        // The window ended up at another size: now that one is made.
        assert!(matches!(
            store.viewer_content((39, 10), false),
            ViewerContent::Preparing
        ));
        let second = receiver.blocking_recv().unwrap();
        assert!(matches!(&second, EncodeDone::Viewer { size: (39, 10), .. }));
        store.on_encoded(second);
        assert!(matches!(
            store.viewer_content((39, 10), false),
            ViewerContent::Ready(_)
        ));

        // One that was under way when the terminal forgot its pictures is not used.
        assert!(matches!(
            store.viewer_content((30, 10), false),
            ViewerContent::Preparing
        ));
        store.forget_encoded();
        store.on_encoded(receiver.blocking_recv().unwrap());
        assert!(matches!(
            store.viewer_content((30, 10), false),
            ViewerContent::Preparing
        ));
        store.on_encoded(receiver.blocking_recv().unwrap());
        assert!(matches!(
            store.viewer_content((30, 10), false),
            ViewerContent::Ready(_)
        ));
    }

    /// When synchronous encoding fails (for example, pictures turned off or a zero-sized
    /// area without a background thread), the viewer reports failure instead of staying
    /// stuck on "Preparing the picture…".
    #[test]
    fn viewer_reports_failure_when_synchronous_encoding_cannot_produce_a_picture() {
        let mut store = ImageStore::new(Graphics::off());
        let image = remote_image("mxc://x/a", Some((2000, 1000)));
        store.open_viewer(&image);
        assert!(matches!(
            store.viewer_content((20, 10), false),
            ViewerContent::Loading
        ));
        store.on_loaded(&image.key, true, Ok(decoded(400, 200)));
        assert_eq!(store.viewer_pixels(), Some((400, 200)));
        for _ in 0..2 {
            assert!(matches!(
                store.viewer_content((20, 10), false),
                ViewerContent::Failed("could not be prepared")
            ));
        }
        assert_eq!(store.viewer_pixels(), None);
    }

    /// With a per-frame encode budget (used on the browser's single thread), only a
    /// bounded number of inline pictures encode per frame; the rest request another frame
    /// and fill in progressively while already-cached pictures reuse their cells for free.
    #[test]
    fn encode_budget_bounds_work_per_frame_and_reuses_cached_cells() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_encode_budget(Some(2));
        let images: Vec<ImageInfo> = (0..5)
            .map(|n| remote_image(&format!("mxc://x/p{n}"), Some((160, 120))))
            .collect();
        store.begin_frame();
        for img in &images {
            store.request(img);
            store.on_loaded(&img.key, false, Ok(decoded(160, 120)));
        }

        // Frame 1: encodes p0 and p1; p2..p4 wait and request another frame.
        store.begin_frame();
        let ready: Vec<bool> = images
            .iter()
            .map(|img| store.inline(&img.key, (16, 6), false).is_some())
            .collect();
        assert_eq!(ready, [true, true, false, false, false]);
        assert!(store.take_redraw());

        // Frame 2: p0 and p1 hit the cache without spending budget; p2 and p3 encode; p4 waits.
        store.begin_frame();
        let ready: Vec<bool> = images
            .iter()
            .map(|img| store.inline(&img.key, (16, 6), false).is_some())
            .collect();
        assert_eq!(ready, [true, true, true, true, false]);
        assert!(store.take_redraw());

        // Frame 3: p4 finishes encoding; no further redraw needed.
        store.begin_frame();
        let ready: Vec<bool> = images
            .iter()
            .map(|img| store.inline(&img.key, (16, 6), false).is_some())
            .collect();
        assert_eq!(ready, [true, true, true, true, true]);
        assert!(!store.take_redraw());

        // Frame 4: all 5 hit cache; zero encodings performed.
        store.begin_frame();
        for img in &images {
            assert!(store.inline(&img.key, (16, 6), false).is_some());
        }
        assert_eq!(store.encoded_this_frame, 0);
        assert!(!store.take_redraw());

        // Clearing drops cached encodings along with entries.
        store.clear();
        assert!(store.entries.is_empty());
    }

    #[test]
    fn layout_follows_what_is_known_about_a_picture() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let sized = remote_image("mxc://x/sized", Some((800, 600)));
        let unsized_ = remote_image("mxc://x/unsized", None);
        assert_eq!(store.slot(&sized, 80), Slot::Cells(32, 12));
        assert_eq!(store.slot(&unsized_, 80), Slot::Cells(24, 8));
        assert_eq!(store.slot(&unsized_, 10), Slot::Cells(10, 3));

        // The size is learned when the picture arrives, and stays known.
        let before = store.layout_rev;
        store.begin_frame();
        store.request(&unsized_);
        store.on_loaded(&unsized_.key, false, Ok(decoded(200, 100)));
        assert!(store.layout_rev > before);
        assert_eq!(store.slot(&unsized_, 80), Slot::Cells(20, 5));

        // A failure takes one line.
        store.request(&sized);
        store.on_loaded(&sized.key, false, Err("too large (34 MB)".into()));
        assert_eq!(
            store.slot(&sized, 80),
            Slot::Failed("too large (34 MB)".into())
        );
        assert_eq!(store.failure(&sized.key), Some("too large (34 MB)"));

        // Off: no space is kept at all.
        let off = ImageStore::new(Graphics::off());
        assert_eq!(off.slot(&sized, 80), Slot::Off);
    }

    #[test]
    fn requests_are_made_once_and_results_nobody_waits_for_are_dropped() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let image = remote_image("mxc://x/a", Some((100, 100)));
        store.begin_frame();
        store.request(&image);
        store.request(&image);
        store.begin_frame();
        store.request(&image);
        let requests = store.take_requests();
        assert_eq!(requests.len(), 1);
        assert!(!requests[0].full);
        assert!(store.is_loading(&image.key));
        assert!(store.inline(&image.key, (10, 5), false).is_none());

        store.on_loaded(&image.key, false, Ok(decoded(100, 100)));
        assert!(!store.is_loading(&image.key));
        assert!(store.inline(&image.key, (10, 5), false).is_some());
        // Still there: no second request.
        store.request(&image);
        assert!(store.take_requests().is_empty());

        // A result for something never asked for is ignored.
        store.on_loaded("mxc://x/other", false, Ok(decoded(10, 10)));
        assert!(store.inline("mxc://x/other", (10, 5), false).is_none());

        // With pictures off nothing is requested.
        let mut off = ImageStore::new(Graphics::off());
        off.request(&image);
        assert!(off.take_requests().is_empty());
    }

    #[test]
    fn the_cache_drops_what_was_unused_for_longest() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        // 640x480 RGBA is about 1.2 MB, so 64 MB hold a bit over fifty of them.
        let images: Vec<ImageInfo> = (0..80)
            .map(|n| remote_image(&format!("mxc://x/{n}"), Some((640, 480))))
            .collect();
        for image in &images {
            store.begin_frame();
            store.request(image);
            store.on_loaded(&image.key, false, Ok(decoded(640, 480)));
        }
        let bytes: usize = store.entries.values().map(Entry::bytes).sum();
        assert!(bytes <= CACHE_BYTES, "{bytes}");
        assert!(store.entries.len() < images.len());
        // The newest are kept, the oldest are gone and would be asked for again.
        assert!(store.inline(&images[79].key, (10, 5), false).is_some());
        assert!(!store.entries.contains_key(&images[0].key));
        store.take_requests();
        store.begin_frame();
        store.request(&images[0]);
        assert_eq!(store.take_requests().len(), 1);
        // Its size is still known, so the layout does not change while it reloads.
        assert_eq!(store.learned.get(&images[0].key), Some(&(640, 480)));
    }

    #[test]
    fn kitty_pictures_are_deleted_from_the_terminal_when_dropped() {
        let mut store = ImageStore::new(kitty());
        let image = remote_image("mxc://x/a", Some((100, 100)));
        store.begin_frame();
        store.request(&image);
        store.on_loaded(&image.key, false, Ok(decoded(100, 100)));
        assert!(store.cleanup_sequence(false).is_empty());

        let first = store.inline(&image.key, (10, 5), false).unwrap().kitty_id;
        assert!(first.is_some());
        // Another size: the old encoding is of no use any more.
        let second = store.inline(&image.key, (8, 4), false).unwrap().kitty_id;
        assert_ne!(first, second);
        let sequence = store.cleanup_sequence(false);
        assert_eq!(
            sequence,
            format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", first.unwrap())
        );
        // Quitting deletes the rest.
        let sequence = store.cleanup_sequence(true);
        assert!(sequence.contains(&format!("i={},", second.unwrap())));
        assert!(store.cleanup_sequence(true).is_empty());

        // Half blocks leave nothing in the terminal.
        let mut plain = ImageStore::new(Graphics::halfblocks());
        plain.begin_frame();
        plain.request(&image);
        plain.on_loaded(&image.key, false, Ok(decoded(100, 100)));
        plain.inline(&image.key, (10, 5), false).unwrap();
        assert!(plain.cleanup_sequence(true).is_empty());
    }

    #[test]
    fn a_transmission_that_was_painted_over_is_made_again() {
        let mut store = ImageStore::new(kitty());
        let image = remote_image("mxc://x/a", Some((100, 100)));
        store.begin_frame();
        store.request(&image);
        store.on_loaded(&image.key, false, Ok(decoded(100, 100)));

        // While something may cover it, nothing new is transmitted.
        assert!(store.inline(&image.key, (10, 5), true).is_none());

        let encoded = store.inline(&image.key, (10, 5), false).unwrap();
        assert!(!encoded.shown);
        let id = encoded.kitty_id;
        store.sent_inline(&image.key, 3, 4);
        // The cell was overwritten: the encoding is thrown away and redone.
        store.verify(|_, _| false);
        let encoded = store.inline(&image.key, (10, 5), false).unwrap();
        assert_ne!(encoded.kitty_id, id);
        store.sent_inline(&image.key, 3, 4);
        store.verify(|x, y| (x, y) == (3, 4));
        // Now it is with the terminal, and a popup on top is no problem any more.
        let encoded = store.inline(&image.key, (10, 5), true).unwrap();
        assert!(encoded.shown);
    }

    #[test]
    fn viewer_loads_the_whole_file_and_rescues_a_failed_thumbnail() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let image = remote_image("mxc://x/a", Some((2000, 1000)));
        store.begin_frame();
        store.request(&image);
        store.on_loaded(&image.key, false, Err("could not be loaded".into()));
        store.take_requests();

        store.open_viewer(&image);
        let requests = store.take_requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].full);
        assert!(matches!(
            store.viewer_content((80, 20), false),
            ViewerContent::Loading
        ));
        // A result for another picture changes nothing.
        store.on_loaded("mxc://x/other", true, Ok(decoded(10, 10)));
        assert!(matches!(
            store.viewer_content((80, 20), false),
            ViewerContent::Loading
        ));

        store.on_loaded(&image.key, true, Ok(decoded(2000, 1000)));
        assert_eq!(store.viewer_pixels(), Some((2000, 1000)));
        match store.viewer_content((80, 20), false) {
            ViewerContent::Ready(encoded) => assert_eq!(encoded.size, (80, 20)),
            _ => panic!("not ready"),
        }
        // The message's picture works again too.
        assert_eq!(store.failure(&image.key), None);
        assert!(store.inline(&image.key, (40, 10), false).is_some());

        store.close_viewer();
        assert!(!store.viewer_open());
        // A late result for the closed viewer is ignored.
        store.on_loaded(&image.key, true, Err("late".into()));
        assert!(!store.viewer_open());
    }

    #[test]
    fn viewer_failure_is_reported() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let image = remote_image("mxc://x/a", None);
        store.open_viewer(&image);
        store.on_loaded(&image.key, true, Err("too large (34 MB)".into()));
        assert!(matches!(
            store.viewer_content((80, 20), false),
            ViewerContent::Failed("too large (34 MB)")
        ));
    }

    #[test]
    fn custom_emoji_pictures_are_only_fetched_for_kitty_and_a_few_at_a_time() {
        // Half blocks or pictures off: the names stay, nothing is fetched.
        for graphics in [Graphics::halfblocks(), Graphics::off()] {
            let mut store = ImageStore::new(graphics);
            store.begin_frame();
            store.request_emote("mxc://example.org/blob");
            assert!(store.take_emote_requests().is_empty());
            assert!(!store.emote_pictures());
            assert!(!store.emote_ready("mxc://example.org/blob"));
        }

        let mut store = ImageStore::new(kitty());
        store.begin_frame();
        // Only plain `mxc://` addresses are asked for.
        for bad in ["https://example.org/blob", "mxc://example.org/a/b", ""] {
            store.request_emote(bad);
        }
        assert!(store.take_emote_requests().is_empty());

        // A screen full of new ones: a few are on their way, the rest wait.
        let urls: Vec<String> = (0..20).map(|n| format!("mxc://example.org/e{n}")).collect();
        for url in &urls {
            store.request_emote(url);
        }
        let first = store.take_emote_requests();
        assert_eq!(first.len(), EMOTE_IN_FLIGHT);
        // Asked again on the next frame: nothing more while those are on their way.
        store.begin_frame();
        for url in &urls {
            store.request_emote(url);
        }
        assert!(store.take_emote_requests().is_empty());
        // One answer makes room for one more.
        store.on_emote(&first[0], Ok(decoded(64, 64)));
        store.begin_frame();
        for url in &urls {
            store.request_emote(url);
        }
        assert_eq!(store.take_emote_requests(), [urls[EMOTE_IN_FLIGHT].clone()]);
    }

    #[test]
    fn the_pause_before_a_failed_picture_is_asked_for_again_doubles_up_to_a_limit() {
        let minutes = |failures| retry_wait(failures).as_secs() / 60;
        assert_eq!(
            (1..=7).map(minutes).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 30, 30]
        );
        assert_eq!(minutes(u32::MAX), 30);
    }

    /// A failed picture is fetched again only once its pause is over and only as it is
    /// drawn again; the pause then doubles. (The clock is the pause's end, set by hand.)
    #[test]
    fn a_failed_custom_emoji_picture_is_tried_again_after_a_growing_pause() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://example.org/flaky";
        let due = |store: &mut ImageStore| {
            store.emotes.get_mut(url).unwrap().state = SmallState::Failed {
                retry_at: Instant::now(),
            };
        };
        store.begin_frame();
        store.request_emote(url);
        assert_eq!(store.take_emote_requests().len(), 1);
        store.on_emote(url, Err("could not be loaded".into()));
        assert_eq!(store.emotes[url].failures, 1);

        // Within the pause, drawn again and again: nothing is asked for.
        store.begin_frame();
        store.request_emote(url);
        assert!(store.take_emote_requests().is_empty());

        // Over, but not drawn: nothing happens.
        due(&mut store);
        store.begin_frame();
        assert!(store.take_emote_requests().is_empty());
        assert!(matches!(store.emotes[url].state, SmallState::Failed { .. }));

        // Over, and drawn: asked for once, and the name stays while it loads.
        store.request_emote(url);
        assert_eq!(store.take_emote_requests(), [url]);
        assert!(!store.emote_ready(url));
        store.request_emote(url);
        assert!(store.take_emote_requests().is_empty());

        // Failing again waits twice as long.
        store.on_emote(url, Err("could not be loaded".into()));
        assert_eq!(store.emotes[url].failures, 2);
        let SmallState::Failed { retry_at } = store.emotes[url].state else {
            panic!("failed");
        };
        assert!(retry_at > Instant::now() + Duration::from_secs(100));

        // And a later try that works is drawn.
        due(&mut store);
        store.request_emote(url);
        assert_eq!(store.take_emote_requests(), [url]);
        store.on_emote(url, Ok(decoded(64, 64)));
        assert!(store.emote_ready(url));
        assert_eq!(store.emotes[url].failures, 0);
    }

    /// Failed pictures that are all due at once are fetched a few at a time.
    #[test]
    fn failed_pictures_due_at_once_are_fetched_only_a_few_at_a_time() {
        let mut store = ImageStore::new(kitty());
        let urls: Vec<String> = (0..EMOTE_IN_FLIGHT + 3)
            .map(|n| format!("mxc://example.org/e{n}"))
            .collect();
        store.begin_frame();
        for url in &urls {
            store.emotes.insert(
                url.clone(),
                Small {
                    state: SmallState::Failed {
                        retry_at: Instant::now(),
                    },
                    used: 0,
                    failures: 1,
                    timeouts: 0,
                },
            );
        }
        store.request_emotes(urls.iter().map(String::as_str));
        assert_eq!(store.take_emote_requests().len(), EMOTE_IN_FLIGHT);
    }

    /// A room picture that failed stays failed, whatever time it is.
    #[test]
    fn a_failed_room_picture_is_not_tried_again() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://example.org/room";
        store.begin_frame();
        assert!(store.request_avatar(url).is_none());
        assert_eq!(store.take_avatar_requests().len(), 1);
        store.on_avatar(url, Err("could not be loaded".into()));
        store.avatars.get_mut(url).unwrap().state = SmallState::Failed {
            retry_at: Instant::now(),
        };
        store.begin_frame();
        assert!(store.request_avatar(url).is_none());
        assert!(store.take_avatar_requests().is_empty());
    }

    #[test]
    fn a_custom_emoji_picture_that_arrives_changes_the_layout_and_one_that_fails_does_not() {
        let mut store = ImageStore::new(kitty());
        let (good, bad) = ("mxc://example.org/good", "mxc://example.org/bad");
        store.begin_frame();
        store.request_emote(good);
        store.request_emote(bad);
        assert_eq!(store.take_emote_requests().len(), 2);
        assert!(!store.emote_ready(good));
        assert!(store.emote(good, EMOTE_CELLS, false).is_none());

        let before = store.emote_rev;
        store.on_emote(bad, Err("could not be loaded".into()));
        assert_eq!(store.emote_rev, before);
        assert!(!store.emote_ready(bad));
        // A failure is not asked for again at once.
        store.request_emote(bad);
        assert!(store.take_emote_requests().is_empty());

        store.on_emote(good, Ok(decoded(128, 64)));
        assert!(store.emote_rev > before);
        assert!(store.emote_ready(good));
        // Nothing new is sent to the terminal while a popup may cover it.
        assert!(store.emote(good, EMOTE_CELLS, true).is_none());
        let encoded = store.emote(good, EMOTE_CELLS, false).unwrap();
        assert_eq!(encoded.size, EMOTE_CELLS);
        // The whole box, 2x10 by 20 pixels, transparent where the picture is not.
        assert_eq!(encoded.bytes, 20 * 20 * 4);
        assert!(!encoded.shown);
        store.sent_emote(good, EMOTE_CELLS, 4, 2);
        store.verify(|x, y| (x, y) == (4, 2));
        assert!(store.emote(good, EMOTE_CELLS, true).unwrap().shown);

        // A late or unasked-for answer changes nothing.
        let rev = store.emote_rev;
        store.on_emote(good, Ok(decoded(10, 10)));
        store.on_emote("mxc://example.org/never", Ok(decoded(10, 10)));
        assert_eq!(store.emote_rev, rev);
        assert!(!store.emote_ready("mxc://example.org/never"));

        // Logging out forgets them, and the lines show names again.
        store.clear();
        assert!(!store.emote_ready(good));
        assert!(store.emote_rev > rev);
    }

    #[test]
    fn a_custom_emoji_whose_data_is_painted_over_goes_with_another_copy_in_the_next_frame() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://example.org/blob";
        store.begin_frame();
        store.request_emote(url);
        store.on_emote(url, Ok(decoded(64, 64)));

        // The copy at (2, 3) carries the data, and something drawn later in the frame
        // goes over it: the picture is freed, and the frame is to be drawn again.
        assert!(!store.emote_painted_over(2, 3));
        assert!(store.emote(url, EMOTE_CELLS, false).is_some());
        store.sent_emote(url, EMOTE_CELLS, 2, 3);
        store.verify(|_, _| false);
        assert!(store.take_redraw());
        assert!(!store.take_redraw());
        assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 1);

        // Then that cell is passed over, and the copy at (10, 5) carries it.
        store.begin_frame();
        assert!(store.emote_painted_over(2, 3));
        assert!(store.emote(url, EMOTE_CELLS, true).is_none());
        assert!(!store.emote(url, EMOTE_CELLS, false).unwrap().shown);
        store.sent_emote(url, EMOTE_CELLS, 10, 5);
        store.verify(|x, y| (x, y) == (10, 5));
        assert!(!store.take_redraw());
        assert!(!store.emote_painted_over(2, 3));

        // From then on every copy refers to it, wherever it is: nothing is sent or
        // freed again, and no frame asks for another.
        for _ in 0..3 {
            store.begin_frame();
            assert!(store.emote(url, EMOTE_CELLS, false).unwrap().shown);
            store.verify(|_, _| false);
            assert!(!store.take_redraw());
            assert!(store.cleanup_sequence(false).is_empty());
        }
    }

    #[test]
    fn custom_emoji_pictures_have_their_own_limit() {
        let mut store = ImageStore::new(kitty());
        for n in 0..EMOTE_ENTRIES + 20 {
            store.begin_frame();
            let url = format!("mxc://x/e{n}");
            store.request_emote(&url);
            store.on_emote(&url, Ok(decoded(64, 64)));
            assert!(store.emote(&url, EMOTE_CELLS, false).is_some());
        }
        assert_eq!(store.emotes.len(), EMOTE_ENTRIES);
        // The oldest are gone, their copies in the terminal are freed, and room
        // pictures and pictures in messages are not touched by any of it.
        assert!(!store.emote_ready("mxc://x/e0"));
        assert!(store.emote_ready(&format!("mxc://x/e{}", EMOTE_ENTRIES + 19)));
        assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 20);
        assert!(store.entries.is_empty() && store.avatars.is_empty());
    }

    /// In a line of text, and big in two or three rows: each is made once, all of them
    /// stay while they are drawn, and all go with the picture.
    #[test]
    fn a_custom_emoji_is_made_for_each_size_it_is_drawn_at() {
        let mut store = ImageStore::new(kitty());
        let url = "mxc://x/blob";
        store.request_emote(url);
        store.on_emote(url, Ok(decoded(128, 128)));
        let sizes = [EMOTE_CELLS, (4, 2), (6, 3)];
        for _ in 0..3 {
            store.begin_frame();
            for cells in sizes {
                let made = store.emote(url, cells, false).unwrap();
                assert_eq!(made.size, cells);
                let pixels = usize::from(cells.0) * 10 * usize::from(cells.1) * 20;
                assert_eq!(made.bytes, pixels * 4);
                if !made.shown {
                    store.sent_emote(url, cells, cells.0, cells.1);
                }
            }
            store.verify(|_, _| true);
        }
        // Each was sent once, and is told apart from the others when it is painted over.
        assert!(
            sizes
                .iter()
                .all(|cells| store.emote(url, *cells, true).is_some())
        );
        store.begin_frame();
        let small = store.emotes.get_mut(url).unwrap();
        let SmallState::Ready { encoded, .. } = &mut small.state else {
            panic!("the picture is there");
        };
        assert_eq!(encoded.len(), 3);
        encoded[1].shown = false;
        assert!(store.emote(url, (4, 2), false).is_some());
        store.sent_emote(url, (4, 2), 7, 7);
        store.verify(|_, _| false);
        assert_eq!(store.cleanup_sequence(false).matches("a=d,d=I").count(), 1);
        assert!(store.emote(url, EMOTE_CELLS, true).unwrap().shown);
        assert!(store.emote(url, (6, 3), true).unwrap().shown);
    }

    /// Large ones are kept by the memory they take, not only by their number; those on
    /// screen stay whatever they take.
    #[test]
    fn custom_emoji_pictures_have_a_limit_of_memory_too() {
        let mut store = ImageStore::new(kitty());
        let bytes = |store: &ImageStore| store.emotes.values().map(Small::bytes).sum::<usize>();
        for n in 0..EMOTE_ENTRIES {
            store.begin_frame();
            let url = format!("mxc://x/e{n}");
            store.request_emote(&url);
            store.on_emote(&url, Ok(decoded(128, 128)));
            for cells in [EMOTE_CELLS, (6, 3)] {
                assert!(store.emote(&url, cells, false).is_some());
            }
            assert!(bytes(&store) <= EMOTE_BYTES, "{n}: {}", bytes(&store));
        }
        assert!(store.emotes.len() > 60, "{}", store.emotes.len());
        assert!(store.emotes.len() < EMOTE_ENTRIES);
        assert!(!store.emote_ready("mxc://x/e0"));
        assert!(store.emote_ready(&format!("mxc://x/e{}", EMOTE_ENTRIES - 1)));

        // More than fits, all in one frame: none of them is dropped.
        let mut store = ImageStore::new(kitty());
        store.begin_frame();
        let urls: Vec<String> = (0..150).map(|n| format!("mxc://x/e{n}")).collect();
        for url in &urls {
            store.request_emote(url);
            store.on_emote(url, Ok(decoded(128, 128)));
            assert!(store.emote(url, EMOTE_CELLS, false).is_some());
        }
        assert!(bytes(&store) > EMOTE_BYTES);
        assert!(urls.iter().all(|url| store.emote_ready(url)));
        // The next frame that adds one drops those not on screen any more.
        store.begin_frame();
        store.request_emote("mxc://x/new");
        store.on_emote("mxc://x/new", Ok(decoded(128, 128)));
        assert!(store.emote("mxc://x/new", EMOTE_CELLS, false).is_some());
        assert!(bytes(&store) <= EMOTE_BYTES);
    }

    /// One asked for long ago (a reaction's, not drawn since) that arrives when the memory
    /// is used up: what was on screen before it goes, not the one just fetched.
    #[test]
    fn a_custom_emoji_that_arrives_late_is_not_dropped_for_the_room_it_takes() {
        let mut store = ImageStore::new(kitty());
        store.begin_frame();
        store.request_emote("mxc://x/late");
        for n in 0..EMOTE_BYTES / (128 * 128 * 4) {
            store.begin_frame();
            let url = format!("mxc://x/e{n}");
            store.request_emote(&url);
            store.on_emote(&url, Ok(decoded(128, 128)));
        }
        let bytes = |store: &ImageStore| store.emotes.values().map(Small::bytes).sum::<usize>();
        assert_eq!(bytes(&store), EMOTE_BYTES);
        assert!(store.emote_ready("mxc://x/e0"));
        store.begin_frame();
        store.on_emote("mxc://x/late", Ok(decoded(128, 128)));
        assert!(store.emote_ready("mxc://x/late"));
        assert!(!store.emote_ready("mxc://x/e0"));
        assert!(store.emote_ready("mxc://x/e1"));
        assert_eq!(bytes(&store), EMOTE_BYTES);
    }

    #[test]
    fn request_avatar_fetches_pixels_even_without_kitty() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let url = "mxc://example.org/room-avatar";
        // First request queues a fetch and returns None immediately.
        assert!(store.request_avatar(url).is_none());
        assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);
        // A duplicate request while Loading does not enqueue a second fetch.
        assert!(store.request_avatar(url).is_none());
        assert!(store.take_avatar_requests().is_empty());
        // Once delivered, request_avatar returns the 96x96 pixels.
        store.on_avatar(url, Ok(decoded(96, 96)));
        assert_eq!(store.request_avatar(url).unwrap().width(), 96);
        assert_eq!(store.request_avatar(url).unwrap().height(), 96);
    }

    #[test]
    fn browser_store_skips_oversized_encrypted_without_thumbnail() {
        use std::io::{Cursor, Read};

        use matrix_sdk::ruma::MxcUri;
        use matrix_sdk::ruma::events::room::{EncryptedFile, MediaSource};
        use matrix_sdk_base::crypto::AttachmentEncryptor;

        let encrypted = |url: &str| {
            let mut input = Cursor::new(b"x");
            let mut enc = AttachmentEncryptor::new(&mut input);
            let mut cipher = Vec::new();
            enc.read_to_end(&mut cipher).unwrap();
            let keys = enc.finish();
            MediaSource::Encrypted(Box::new(EncryptedFile::new(
                <&MxcUri>::from(url).to_owned(),
                keys.encryption_info,
                keys.hashes,
            )))
        };

        let huge_no_thumb = ImageInfo {
            key: "mxc://example.org/huge".into(),
            source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: encrypted("mxc://example.org/huge"),
                thumbnail: None,
            })),
            name: "photo.png".into(),
            caption: None,
            dimensions: Some((8000, 8000)),
            size: Some(2_200_000),
            mime: Some("image/png".into()),
            sticker: false,
            blurhash: None,
            animated: None,
        };
        let photo_12mp_no_thumb = ImageInfo {
            key: "mxc://example.org/12mp".into(),
            dimensions: Some((4032, 3024)),
            ..huge_no_thumb.clone()
        };
        let huge_with_thumb = ImageInfo {
            key: "mxc://example.org/with-thumb".into(),
            source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: encrypted("mxc://example.org/with-thumb"),
                thumbnail: Some((encrypted("mxc://example.org/thumb"), Some(90_000))),
            })),
            ..huge_no_thumb.clone()
        };

        // Browser: >50 MP encrypted picture without thumbnail fails immediately without
        // emitting any inline or viewer fetch request, while 12 MP (<= 50 MP) is allowed
        // for `createImageBitmap`.
        let mut browser = ImageStore::new(Graphics::halfblocks());
        browser.set_platform(Platform::Browser);
        browser.begin_frame();
        assert!(matches!(
            browser.slot(&photo_12mp_no_thumb, 80),
            Slot::Cells(_, _)
        ));
        assert_eq!(
            browser.slot(&huge_no_thumb, 80),
            Slot::Failed("too large to show here".to_owned())
        );
        browser.request(&huge_no_thumb);
        assert!(browser.take_requests().is_empty());
        assert_eq!(
            browser.failure(&huge_no_thumb.key),
            Some("too large to show here")
        );
        browser.open_viewer(&huge_no_thumb);
        assert!(browser.take_requests().is_empty());
        assert!(matches!(
            browser.viewer_content((40, 20), false),
            ViewerContent::Failed("too large to show here")
        ));

        // Browser: same huge encrypted picture WITH a sender thumbnail is still requested.
        assert!(matches!(
            browser.slot(&huge_with_thumb, 80),
            Slot::Cells(_, _)
        ));
        browser.request(&huge_with_thumb);
        assert_eq!(browser.take_requests().len(), 1);
        browser.open_viewer(&huge_with_thumb);
        assert_eq!(browser.take_requests().len(), 1);

        // Terminal: never skips download for browser limits.
        let mut terminal = ImageStore::new(Graphics::halfblocks());
        terminal.begin_frame();
        assert!(matches!(
            terminal.slot(&huge_no_thumb, 80),
            Slot::Cells(_, _)
        ));
        terminal.request(&huge_no_thumb);
        assert_eq!(terminal.take_requests().len(), 1);
        terminal.open_viewer(&huge_no_thumb);
        assert_eq!(terminal.take_requests().len(), 1);
    }

    #[test]
    fn browser_emotes_queue_store_rescale_backoff_and_clear() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        assert!(store.browser_emotes());
        assert!(store.emote_pictures());
        store.begin_frame();
        let url_static = "mxc://example.org/blob-static";
        let url_anim = "mxc://example.org/blob-anim";
        store.request_emotes([url_static, url_anim]);
        let reqs = store.take_emote_requests();
        assert_eq!(reqs, vec![url_static, url_anim]);
        assert!(!store.emote_ready(url_static));

        // Compact static PNG stores directly and exposes opaque id to both AvatarLayer and picker.
        let png = b"\x89PNG\r\n\x1a\nstatic-emote".to_vec();
        store.on_emote_bytes(url_static, png.clone(), "image/png", (64, 64));
        assert!(store.emote_ready(url_static));
        let (id, bytes, mime) = store.emote_image(url_static).expect("browser emote ready");
        assert_eq!(bytes, png.as_slice());
        assert_eq!(mime, "image/png");
        assert!(store.has_avatar(id));
        assert_eq!(store.avatar_bytes(id), Some((png.as_slice(), "image/png")));
        assert!(store.place_emote(url_static, Rect::new(4, 2, 2, 1), false));
        assert_eq!(store.avatar_placements().len(), 1);
        assert_eq!(store.avatar_placements()[0].kind, AvatarKind::Emote);
        assert_eq!(store.avatar_placements()[0].id, id);

        // Covered placement omits the emote so it cannot poke over a modal.
        store.begin_frame();
        assert!(!store.place_emote(url_static, Rect::new(4, 2, 2, 1), true));
        assert!(store.avatar_placements().is_empty());

        // Animated GIF queues browser-side downscale instead of storing raw frames.
        store.on_emote_bytes(url_anim, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
        assert!(!store.emote_ready(url_anim));
        let reqs = store.take_os_requests();
        let rescale_id = match reqs.as_slice() {
            [
                OsRequest::DownscaleAvatar {
                    id, crop: false, ..
                },
            ] => *id,
            other => {
                panic!("expected DownscaleAvatar(crop=false) for animated emote, got {other:?}")
            }
        };
        assert!(store.has_pending_avatar_rescale(rescale_id));
        assert!(store.on_browser_avatar_scaled(
            rescale_id,
            Ok((b"\x89PNG\r\n\x1a\nstill".to_vec(), "image/png")),
        ));
        assert!(store.emote_ready(url_anim));
        assert!(!store.has_pending_avatar_rescale(rescale_id));

        // Failure enters retry cooldown and hides emote_ready until cooldown passes.
        let rev_before = store.emote_rev;
        store.on_browser_avatar_failed(id);
        assert!(store.emote_rev > rev_before);
        assert!(!store.emote_ready(url_static));

        // Clear wipes all browser emote bytes, requests, and placements.
        store.clear();
        assert!(!store.has_avatar(id));
        assert!(!store.emote_ready(url_static));
        assert!(!store.emote_ready(url_anim));
        assert_eq!(store.emote_bytes_total, 0);
        assert!(store.avatar_placements().is_empty());
    }

    #[test]
    fn browser_late_emote_arrival_refreshes_used_before_eviction() {
        let png = b"\x89PNG\r\n\x1a\nlate".to_vec();

        // 1. Direct `on_emote_bytes` arrival path into a full BROWSER_EMOTE_BYTES cache:
        //    without `small.used = self.frame`, `late_url` (`used = 1`) would be evicted
        //    immediately when its bytes push total past BROWSER_EMOTE_BYTES.
        {
            let mut store = ImageStore::new(Graphics::halfblocks());
            store.set_platform(Platform::Browser);
            let late_url = "mxc://example.org/late-direct";
            store.begin_frame();
            store.request_emotes([late_url]);
            assert_eq!(store.take_emote_requests(), [late_url]);

            let fill = vec![0x42u8; 64 * 1024];
            for i in 0..BROWSER_EMOTE_ENTRIES - 2 {
                let url = format!("mxc://example.org/fill-{i}");
                store.frame = (i as u64) + 2;
                store.request_emotes([url.as_str()]);
                let _ = store.take_emote_requests();
                store.on_emote_bytes(&url, fill.clone(), "image/png", (32, 32));
            }
            // One 128 KiB scaled entry fills total to exactly BROWSER_EMOTE_BYTES (16 MiB)
            // while keeping total entries at BROWSER_EMOTE_ENTRIES (256).
            let extra_url = "mxc://example.org/fill-extra";
            store.frame = (BROWSER_EMOTE_ENTRIES as u64) + 10;
            store.request_emotes([extra_url]);
            let _ = store.take_emote_requests();
            store.on_emote_bytes(extra_url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
            let reqs = store.take_os_requests();
            let [OsRequest::DownscaleAvatar { id: extra_id, .. }] = reqs.as_slice() else {
                panic!("expected DownscaleAvatar for fill-extra");
            };
            assert!(
                store.on_browser_avatar_scaled(
                    *extra_id,
                    Ok((vec![0x43u8; 128 * 1024], "image/png"))
                )
            );
            assert_eq!(store.emotes.len(), BROWSER_EMOTE_ENTRIES);
            assert_eq!(store.emote_bytes_total, BROWSER_EMOTE_BYTES);

            // Late arrival pushes total to 16 MiB + 64 KiB, forcing byte eviction.
            store.frame = (BROWSER_EMOTE_ENTRIES as u64) + 50;
            store.on_emote_bytes(late_url, fill, "image/png", (32, 32));
            assert!(
                store.emote_ready(late_url),
                "late direct emote must refresh used before evict_emotes()"
            );
            assert!(store.emotes.len() <= BROWSER_EMOTE_ENTRIES);
            assert!(store.emote_bytes_total <= BROWSER_EMOTE_BYTES);
        }

        // 2. Async `finish_browser_emote_scale` arrival path into a full byte budget cache.
        {
            let mut store = ImageStore::new(Graphics::halfblocks());
            store.set_platform(Platform::Browser);
            let late_url = "mxc://example.org/late-scaled";
            store.begin_frame();
            store.request_emotes([late_url]);
            let _ = store.take_emote_requests();
            store.on_emote_bytes(late_url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
            let reqs = store.take_os_requests();
            let [OsRequest::DownscaleAvatar { id: scale_id, .. }] = reqs.as_slice() else {
                panic!("expected DownscaleAvatar");
            };
            let scale_id = *scale_id;

            // Fill to BROWSER_EMOTE_BYTES with 2 MiB scaled PNGs across earlier frames
            // (stays far below BROWSER_EMOTE_ENTRIES so eviction is purely byte-driven).
            let chunk = vec![1u8; 2 * 1024 * 1024];
            for i in 0..8usize {
                let url = format!("mxc://example.org/big-{i}");
                store.frame = (i as u64) + 2;
                store.request_emotes([url.as_str()]);
                let _ = store.take_emote_requests();
                store.on_emote_bytes(&url, b"GIF89a-anim".to_vec(), "image/gif", (64, 64));
                let reqs = store.take_os_requests();
                let [OsRequest::DownscaleAvatar { id: cid, .. }] = reqs.as_slice() else {
                    panic!("expected DownscaleAvatar for big-{i}");
                };
                assert!(store.on_browser_avatar_scaled(*cid, Ok((chunk.clone(), "image/png"))));
            }
            assert_eq!(store.emote_bytes_total, BROWSER_EMOTE_BYTES);

            // Scaled emote arrives on frame 50: must evict an older 2 MiB entry and survive!
            store.frame = 50;
            assert!(store.on_browser_avatar_scaled(scale_id, Ok((png, "image/png"))));
            assert!(
                store.emote_ready(late_url),
                "late scaled emote must refresh used before evict_emotes()"
            );
            assert!(store.emote_bytes_total <= BROWSER_EMOTE_BYTES);
        }
    }

    #[test]
    fn browser_picker_with_1000_custom_emoji_respects_cache_and_request_bounds() {
        use crate::action::Action;
        use crate::matrix::{CustomEmoji, EmoteCatalog, EmotePack};
        use crate::modal::{MAX_BROWSER_PICKER_EMOTE_REQUESTS, Modal};
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let mut app = crate::app::App::demo();
        app.set_platform(Platform::Browser);
        let mut catalog = EmoteCatalog::default();
        let emojis: Vec<CustomEmoji> = (0..1000)
            .map(|i| CustomEmoji {
                shortcode: format!("e{i}"),
                url: format!("mxc://example.org/e{i}"),
                body: None,
                pack_name: "Huge".into(),
            })
            .collect();
        catalog.packs.push(EmotePack {
            id: "huge-pack".into(),
            room_id: Some("!huge:example.org".into()),
            state_key: Some(String::new()),
            name: "Huge".into(),
            is_enabled_globally: false,
            emojis,
            stickers: Vec::new(),
        });
        app.perform(Action::OpenEmoji);
        if let Some(Modal::Emoji(picker)) = &mut app.modal {
            picker.set_custom(&catalog);
        }
        let custom_indices: Vec<usize> = {
            let Some(Modal::Emoji(picker)) = &app.modal else {
                panic!("picker open");
            };
            (0..picker.results.len())
                .filter(|&i| matches!(picker.results[i], crate::modal::Pick::Custom(_)))
                .collect()
        };
        assert_eq!(custom_indices.len(), 1000);

        let mut term = Terminal::new(TestBackend::new(100, 30)).unwrap();
        // Before the browser reports visible tiles, zero custom emoji are requested.
        term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert!(app.images.take_emote_requests().is_empty());

        // Slide a 64-tile visible window across all 1,000 custom emoji, answering every
        // request with a 64 KiB PNG (64 MiB total across the pack > 16 MiB budget).
        let payload = vec![0x42u8; 64 * 1024];
        let mut seen_requests = 0usize;
        for start in (0..1000).step_by(32) {
            let end = (start + 64).min(1000);
            let window = custom_indices[start..end].to_vec();
            app.set_browser_visible_emotes(window);
            // Pump enough frames for EMOTE_IN_FLIGHT batches to drain.
            for _ in 0..12 {
                term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
                let reqs = app.images.take_emote_requests();
                assert!(reqs.len() <= MAX_BROWSER_PICKER_EMOTE_REQUESTS);
                if reqs.is_empty() {
                    break;
                }
                seen_requests += reqs.len();
                for url in reqs {
                    app.images
                        .on_emote_bytes(&url, payload.clone(), "image/png", (64, 64));
                }
                assert!(app.images.emote_bytes_by_id.len() <= BROWSER_EMOTE_ENTRIES);
                assert!(app.images.emote_bytes_total <= BROWSER_EMOTE_BYTES);
            }
        }
        assert!(
            seen_requests > 100,
            "expected sliding window to fetch emotes"
        );
        assert!(app.images.emote_bytes_by_id.len() <= BROWSER_EMOTE_ENTRIES);
        assert!(app.images.emote_bytes_total <= BROWSER_EMOTE_BYTES);
    }

    #[test]
    fn browser_avatars_queue_place_cover_evict_and_redact_debug() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        // Terminal halfblocks never records browser avatar placements.
        assert!(!store.browser_avatars());
        store.begin_frame();
        assert!(!store.place_avatar(
            "mxc://example.org/secret-room-avatar",
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        assert!(store.avatar_placements().is_empty());
        assert!(store.take_avatar_requests().is_empty());

        // Switching to Platform::Browser enables browser avatar placements.
        store.set_platform(Platform::Browser);
        assert!(store.browser_avatars());

        let room_url = "mxc://example.org/secret-room-avatar";
        let user_url = "mxc://example.org/secret-user-avatar";
        let broken_url = "mxc://example.org/broken-avatar";

        // First frame queues fetches and leaves tiles underneath (no placement yet).
        store.begin_frame();
        assert!(!store.place_avatar(
            room_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        assert!(!store.place_avatar(
            user_url,
            Rect::new(2, 5, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        assert!(!store.place_avatar(
            broken_url,
            Rect::new(2, 7, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        assert!(store.avatar_placements().is_empty());
        assert_eq!(
            store.take_avatar_requests(),
            vec![
                room_url.to_owned(),
                user_url.to_owned(),
                broken_url.to_owned()
            ]
        );

        // Deliver two header-verified compressed avatars and one failure.
        let room_bytes = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
        let user_bytes = vec![0x89, b'P', b'N', b'G', 4, 5, 6];
        store.on_avatar_bytes(room_url, room_bytes.clone(), "image/jpeg", (96, 96));
        store.on_avatar_bytes(user_url, user_bytes.clone(), "image/png", (64, 64));
        store.on_avatar(broken_url, Err("not found".into()));

        // Next frame places the two ready avatars, never the failed one.
        store.begin_frame();
        assert!(store.place_avatar(
            room_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        assert!(store.place_avatar(
            user_url,
            Rect::new(2, 5, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        assert!(!store.place_avatar(
            broken_url,
            Rect::new(2, 7, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        assert_eq!(store.avatar_placements().len(), 2);
        let p_room = store.avatar_placements()[0];
        let p_user = store.avatar_placements()[1];
        assert_eq!(p_room.rect(), Rect::new(2, 3, 2, 1));
        assert_eq!(p_room.kind, AvatarKind::Room);
        assert_eq!(p_room.skip, 0);
        assert_eq!(p_room.total_rows, 1);
        assert_eq!(p_user.rect(), Rect::new(2, 5, 2, 1));
        assert_eq!(p_user.kind, AvatarKind::User);
        assert_ne!(p_room.id, p_user.id);

        assert!(store.has_avatar(p_room.id));
        assert!(store.has_avatar(p_user.id));
        assert_eq!(
            store.avatar_bytes(p_room.id),
            Some((room_bytes.as_slice(), "image/jpeg"))
        );
        assert_eq!(
            store.avatar_bytes(p_user.id),
            Some((user_bytes.as_slice(), "image/png"))
        );

        // Privacy: Debug of both store and placements never reveals mxc:// URLs.
        let debug_text = format!("{store:?} {:?}", store.avatar_placements());
        assert!(!debug_text.contains("mxc://"), "{debug_text}");
        assert!(!debug_text.contains("secret-"), "{debug_text}");

        // Covered frame suppresses placement while keeping entries cached.
        store.begin_frame();
        assert!(!store.place_avatar(
            room_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            true,
        ));
        assert!(store.avatar_placements().is_empty());
        assert!(store.has_avatar(p_room.id));
        assert!(store.avatar_bytes(p_room.id).is_some());

        // Verifying against a cutout drops wholly covered placements while keeping uncovered ones.
        let guard_for = |rect: Rect| BrowserAvatarGuard {
            cells: rect
                .positions()
                .map(|pos| SavedAvatarCell {
                    x: pos.x,
                    y: pos.y,
                    saved: Cell::default(),
                    expected_fg: Color::Reset,
                    expected_bg: Color::Reset,
                    expected_modifier: Modifier::empty(),
                })
                .collect(),
        };
        store.begin_frame();
        let room_rect = Rect::new(2, 3, 2, 1);
        assert!(store.place_avatar(room_url, room_rect, 0, 1, AvatarKind::Room, false));
        store.set_last_avatar_guard(guard_for(room_rect));
        let user_rect = Rect::new(2, 5, 2, 1);
        assert!(store.place_avatar(user_url, user_rect, 0, 1, AvatarKind::User, false));
        store.set_last_avatar_guard(guard_for(user_rect));
        let cutout = Rect::new(0, 2, 10, 2);
        let _ = store
            .verify_browser_avatars(|_, _, _, _, _| true, |x, y| cutout.contains((x, y).into()));
        assert_eq!(store.avatar_placements(), &[p_user]);

        // Eviction uses the tighter 128-entry browser cap and drops old entries from
        // `avatar_bytes_by_id`; re-fetching yields a strictly newer id.
        let evicted_id = p_room.id;
        for n in 0..BROWSER_AVATAR_ENTRIES + 10 {
            store.begin_frame();
            let filler = format!("mxc://example.org/filler-{n}");
            let _ = store.place_avatar(
                &filler,
                Rect::new(2, 3, 2, 1),
                0,
                1,
                AvatarKind::Room,
                false,
            );
            store.on_avatar_bytes(&filler, vec![0x89, b'P', b'N', b'G'], "image/png", (32, 32));
        }
        assert!(!store.has_avatar(evicted_id));
        assert!(store.avatar_bytes(evicted_id).is_none());
        assert!(store.avatar_bytes_by_id.len() <= BROWSER_AVATAR_ENTRIES);

        // Re-fetching the evicted URL allocates a strictly newer id.
        store.begin_frame();
        assert!(!store.place_avatar(
            room_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        store.on_avatar_bytes(room_url, room_bytes.clone(), "image/jpeg", (96, 96));
        store.begin_frame();
        assert!(store.place_avatar(
            room_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        ));
        let new_id = store.avatar_placements()[0].id;
        assert!(new_id > evicted_id);
        assert!(store.has_avatar(new_id));
        assert_eq!(
            store.avatar_bytes(new_id),
            Some((room_bytes.as_slice(), "image/jpeg"))
        );

        // Disabling browser avatars clears active placements immediately.
        store.set_browser_avatars(false);
        assert!(!store.browser_avatars());
        assert!(store.avatar_placements().is_empty());
        store.set_browser_avatars(true);
        assert!(store.browser_avatars());

        // `clear()` (logout) wipes placements and cached byte handles.
        store.clear();
        assert!(store.avatar_placements().is_empty());
        assert!(!store.has_avatar(new_id));
        assert!(store.avatar_bytes(new_id).is_none());
    }

    #[test]
    fn terminal_avatar_path_keeps_original_pixel_format_and_empty_browser_index() {
        let rgb = image::RgbImage::from_pixel(32, 32, image::Rgb([12, 34, 56]));
        let rgb_decoded = || Decoded {
            pixels: Arc::new(DynamicImage::ImageRgb8(rgb.clone())),
            original: (32, 32),
            moves: false,
        };
        let url = "mxc://example.org/terminal-avatar";

        // Terminal kitty path: RGB8 stays RGB8 (no alpha added, no browser id map populated).
        let mut kitty_store = ImageStore::new(kitty());
        kitty_store.set_platform(Platform::Terminal);
        kitty_store.begin_frame();
        assert!(kitty_store.request_avatar(url).is_none());
        kitty_store.on_avatar(url, Ok(rgb_decoded()));
        let pixels = kitty_store
            .request_avatar(url)
            .expect("avatar cached on terminal");
        assert!(
            pixels.as_rgb8().is_some(),
            "terminal avatar must not be converted to RGBA8"
        );
        assert!(pixels.as_rgba8().is_none());
        assert!(kitty_store.avatar_bytes_by_id.is_empty());
        assert!(kitty_store.avatar_placements().is_empty());

        // Browser path: stores compressed bytes directly without RGBA decode or PNG re-encode,
        // and routes oversized (> 512×512) un-thumbnailed fallbacks through DownscaleAvatar.
        let mut web_store = ImageStore::new(Graphics::halfblocks());
        web_store.set_platform(Platform::Browser);
        web_store.begin_frame();
        assert!(!web_store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        web_store.on_avatar_bytes(url, vec![0xFF, 0xD8, 0xFF, 0xE0], "image/jpeg", (96, 96));
        assert!(web_store.take_os_requests().is_empty());
        web_store.begin_frame();
        assert!(web_store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        let id = web_store.avatar_placements()[0].id;
        assert_ne!(id, 0);
        assert_eq!(web_store.avatar_bytes_by_id.len(), 1);
        assert!(web_store.has_avatar(id));
        assert_eq!(
            web_store.avatar_bytes(id),
            Some(([0xFFu8, 0xD8, 0xFF, 0xE0].as_slice(), "image/jpeg"))
        );

        // Oversized (> 512×512) fallback avatar requests async browser downscaling first.
        let big_url = "mxc://example.org/unthumbnailed-avatar";
        web_store.begin_frame();
        assert!(!web_store.place_avatar(
            big_url,
            Rect::new(2, 5, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        web_store.on_avatar_bytes(
            big_url,
            vec![0x89, b'P', b'N', b'G'],
            "image/png",
            (2048, 2048),
        );
        let reqs = web_store.take_os_requests();
        let [
            OsRequest::DownscaleAvatar {
                id: scale_id,
                original,
                crop: true,
                ..
            },
        ] = reqs.as_slice()
        else {
            panic!("expected DownscaleAvatar(crop=true), got {reqs:?}");
        };
        assert_eq!(*original, (2048, 2048));
        let scale_id = *scale_id;
        // Not placed until the browser returns the downscaled bytes.
        web_store.begin_frame();
        assert!(!web_store.place_avatar(
            big_url,
            Rect::new(2, 5, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        assert!(web_store.on_browser_avatar_scaled(
            scale_id,
            Ok((vec![0x89, b'P', b'N', b'G', 9], "image/png"))
        ));
        web_store.begin_frame();
        assert!(web_store.place_avatar(
            big_url,
            Rect::new(2, 5, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        let scaled_av_id = web_store.avatar_placements()[0].id;
        assert_eq!(
            web_store.avatar_bytes(scaled_av_id),
            Some(([0x89u8, b'P', b'N', b'G', 9].as_slice(), "image/png"))
        );
    }

    #[test]
    fn browser_avatar_canvas_failure_backs_off_exponentially_and_resets_on_success() {
        assert_eq!(browser_avatar_retry_wait(1), Duration::from_secs(1));
        assert_eq!(browser_avatar_retry_wait(2), Duration::from_secs(2));
        assert_eq!(browser_avatar_retry_wait(3), Duration::from_secs(4));
        assert_eq!(browser_avatar_retry_wait(4), Duration::from_secs(8));
        assert_eq!(browser_avatar_retry_wait(5), Duration::from_secs(16));
        assert_eq!(browser_avatar_retry_wait(6), Duration::from_secs(32));
        assert_eq!(browser_avatar_retry_wait(7), Duration::from_secs(60));
        assert_eq!(browser_avatar_retry_wait(10), Duration::from_secs(60));

        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        let url = "mxc://example.org/flaky-canvas";

        store.begin_frame();
        assert!(!store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        store.on_avatar_bytes(url, vec![0x89, b'P', b'N', b'G'], "image/png", (64, 64));

        // First draw places it.
        store.begin_frame();
        assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        let id = store.avatar_placements()[0].id;

        // 1st failure: dropped immediately, backs off 1 s.
        let wait1 = store.record_avatar_failure_at(id, Instant::now());
        assert_eq!(wait1, Duration::from_secs(1));
        assert!(store.avatar_placements().is_empty());

        // Next frame during cooldown refuses placement so the initial tile stays visible.
        store.begin_frame();
        assert!(!store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        assert!(store.avatar_placements().is_empty());
        assert!(!store.tick());

        // Cooldown elapses: tick clears `retry_at` (keeping failure count) and asks for a redraw.
        store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
        assert!(store.tick());
        // A second tick before another failure does not re-trigger.
        assert!(!store.tick());

        // Retry places again; if it fails a 2nd and 3rd time, backoff doubles 2 s -> 4 s.
        store.begin_frame();
        assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        assert_eq!(
            store.record_avatar_failure_at(id, Instant::now()),
            Duration::from_secs(2)
        );
        store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
        assert!(store.tick());
        store.begin_frame();
        assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        assert_eq!(
            store.record_avatar_failure_at(id, Instant::now()),
            Duration::from_secs(4)
        );

        // Once a retry succeeds, failure history resets so a later failure starts back at 1 s.
        store.avatar_retries.get_mut(&id).unwrap().retry_at = Some(Instant::now());
        assert!(store.tick());
        store.begin_frame();
        assert!(store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::Room, false));
        store.on_browser_avatar_succeeded(id);
        assert!(store.avatar_retries.is_empty());
        assert_eq!(
            store.record_avatar_failure_at(id, Instant::now()),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn browser_bitmap_lifecycle_decodes_samples_reconciles_and_releases_without_leaks() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_pictures(false);

        // 1. Inline decode -> SampleBitmapRgba -> halfblocks ready -> eviction releases id.
        let info = remote_image("mxc://example.org/secret-inline", None);
        store.begin_frame();
        store.request(&info);
        assert_eq!(store.take_requests().len(), 1);
        assert!(store.is_loading(&info.key));

        store.on_image_bytes(
            &info.key,
            false,
            vec![1, 2, 3, 4],
            "image/webp",
            (400, 200),
            (160, 80),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        assert_eq!(reqs.len(), 1);
        let OsRequest::DecodeImage {
            id: inline_id,
            mime,
            target,
            ..
        } = &reqs[0]
        else {
            panic!("expected DecodeImage, got {reqs:?}");
        };
        let inline_id = *inline_id;
        assert_eq!(*mime, "image/webp");
        assert_eq!(*target, (160, 80));

        // Simulate browser returning EXIF-rotated portrait bitmap (80x160) -> reconciles
        // oriented `learned` dimensions to (200, 400) and requests SampleBitmapRgba.
        assert!(store.on_browser_image_decoded(inline_id, Ok((80, 160))));
        assert_eq!(store.learned.get(&info.key), Some(&(200, 400)));
        assert!(store.is_loading(&info.key));
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::SampleBitmapRgba {
                id: inline_id,
                max: BROWSER_THUMBNAIL_PIXELS,
            }]
        );

        let rgba = vec![200u8; 80 * 120 * 4];
        assert!(store.on_browser_image_rgba(inline_id, 80, 120, rgba));
        assert!(!store.is_loading(&info.key));
        assert!(store.inline(&info.key, (8, 6), false).is_some());

        // Replacing the entry via re-load emits ReleaseImages([inline_id]).
        store.begin_frame();
        store.insert(
            &info.key,
            State::Loading {
                since: Instant::now(),
            },
        );
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![inline_id])]
        );

        // 2. Eviction (over CACHE_ENTRIES) releases evicted bitmap IDs without leaks.
        let mut live_ids = Vec::new();
        let mut evicted_released = Vec::new();
        for n in 0..(CACHE_ENTRIES + 5) {
            store.begin_frame();
            let k = format!("mxc://example.org/ev-{n}");
            let img = remote_image(&k, Some((160, 120)));
            store.request(&img);
            store.on_image_bytes(
                &k,
                false,
                vec![9],
                "image/png",
                (160, 120),
                (160, 120),
                false,
                false,
            );
            let mut decode_id = None;
            for req in store.take_os_requests() {
                match req {
                    OsRequest::DecodeImage { id, .. } => decode_id = Some(id),
                    OsRequest::ReleaseImages(ids) => evicted_released.extend(ids),
                    _ => {}
                }
            }
            let id = decode_id.expect("expected DecodeImage");
            live_ids.push(id);
            assert!(store.on_browser_image_decoded(id, Ok((160, 120))));
            for req in store.take_os_requests() {
                if let OsRequest::ReleaseImages(ids) = req {
                    evicted_released.extend(ids);
                }
            }
        }
        // `info.key` (`State::Loading`) occupies 1 slot that cannot be evicted, and the browser's
        // 16 MiB cache budget fits 218 entries of 160x120 (76 800 B each), so 43 oldest ready
        // entries (`live_ids[..43]`) are evicted across `CACHE_ENTRIES + 5` insertions.
        assert_eq!(evicted_released.len(), 43);
        for id in &evicted_released {
            assert!(live_ids[..43].contains(id));
        }

        // 3. Viewer open -> DecodeImage -> decoded -> SampleBitmapRgba -> close_viewer releases id.
        let v_info = remote_image("mxc://example.org/viewer-pic", Some((4032, 3024)));
        store.open_viewer(&v_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &v_info.key,
            true,
            vec![7, 8],
            "image/heif",
            (4032, 3024),
            (480, 360),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
            panic!("expected viewer DecodeImage");
        };
        let viewer_id = *viewer_id;
        assert!(store.on_browser_image_decoded(viewer_id, Ok((360, 480))));
        assert_eq!(store.viewer_pixels(), Some((3024, 4032)));
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::SampleBitmapRgba {
                id: viewer_id,
                max: BROWSER_FULL_PIXELS,
            }]
        );
        assert!(store.on_browser_image_rgba(viewer_id, 90, 120, vec![50u8; 90 * 120 * 4]));
        assert!(matches!(
            store.viewer_content((40, 20), false),
            ViewerContent::Ready(_)
        ));
        store.close_viewer();
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![viewer_id])]
        );

        // 4. In-flight decode cleared on logout -> late Ok(size) emits immediate ReleaseImages.
        let stale_info = remote_image("mxc://example.org/stale", Some((100, 100)));
        store.begin_frame();
        store.request(&stale_info);
        store.on_image_bytes(
            &stale_info.key,
            false,
            vec![1, 2],
            "image/png",
            (100, 100),
            (100, 100),
            false,
            false,
        );
        let mut stale_id = None;
        for req in store.take_os_requests() {
            match req {
                OsRequest::DecodeImage { id, .. } => stale_id = Some(id),
                OsRequest::ReleaseImages(ids) => evicted_released.extend(ids),
                _ => {}
            }
        }
        let stale_id = stale_id.expect("expected stale DecodeImage");
        store.clear();
        let cleared_releases: Vec<u64> = store
            .take_os_requests()
            .into_iter()
            .flat_map(|req| match req {
                OsRequest::ReleaseImages(ids) => ids,
                _ => Vec::new(),
            })
            .collect();
        let mut all_released: Vec<u64> = evicted_released
            .iter()
            .copied()
            .chain(cleared_releases.iter().copied())
            .collect();
        all_released.sort_unstable();
        live_ids.push(stale_id);
        live_ids.sort_unstable();
        assert_eq!(all_released, live_ids);
        assert!(!store.on_browser_image_decoded(stale_id, Ok((100, 100))));
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![stale_id])]
        );
    }

    #[test]
    fn browser_metrics_updates_font_layout_rev_and_dynamic_decode_targets() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        assert!(store.browser_pictures());
        let rev0 = store.layout_rev;

        // 3x phone: 9.0156 x 18.0 px cell, 390 x 844 px viewport -> inline ~1082x648, viewer 1170x2048.
        store.set_browser_metrics(9.0156, 18.0, 3.0, (390.0, 844.0));
        assert_eq!(store.graphics.font, (9, 18));
        assert_eq!(store.layout_rev, rev0 + 1);
        assert_eq!(store.browser_decode_target(false), (1082, 648));
        assert_eq!(store.browser_decode_target(true), (1170, 2048));

        // Same rounded font does not bump layout_rev needlessly.
        store.set_browser_metrics(9.0156, 18.0, 3.0, (390.0, 844.0));
        assert_eq!(store.layout_rev, rev0 + 1);

        // Changing font size bumps layout_rev again.
        store.set_browser_metrics(12.0, 24.0, 2.0, (800.0, 600.0));
        assert_eq!(store.graphics.font, (12, 24));
        assert_eq!(store.layout_rev, rev0 + 2);
        assert_eq!(store.browser_decode_target(false), (960, 576));
        assert_eq!(store.browser_decode_target(true), (1600, 1200));

        // Disabling real pictures (`images = "halfblocks"`) restores small half-block targets.
        store.set_browser_pictures(false);
        assert!(!store.browser_pictures());
        assert_eq!(store.browser_decode_target(false), BROWSER_THUMBNAIL_PIXELS);
        assert_eq!(store.browser_decode_target(true), BROWSER_FULL_PIXELS);
    }

    #[test]
    fn browser_real_pictures_zero_rgba_16mb_lru_viewer_close_and_cooldown_fallback() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_metrics(9.0, 18.0, 3.0, (390.0, 844.0));
        assert!(store.browser_pictures());

        // 1. Inline decode with real pictures enabled emits ZERO SampleBitmapRgba.
        let info = remote_image("mxc://example.org/real-inline", Some((1280, 720)));
        store.begin_frame();
        store.request(&info);
        let reqs = store.take_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].max_pixels, Some((1080, 648)));
        store.on_image_bytes(
            &info.key,
            false,
            vec![1, 2],
            "image/jpeg",
            (1280, 720),
            (1080, 607),
            false,
            false,
        );
        let os_reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: pic_id, .. }] = os_reqs.as_slice() else {
            panic!("expected DecodeImage");
        };
        let pic_id = *pic_id;
        assert!(store.on_browser_image_decoded(pic_id, Ok((1080, 607))));
        assert!(
            store.take_os_requests().is_empty(),
            "real picture decode must NOT request SampleBitmapRgba"
        );
        assert!(!store.is_loading(&info.key));
        assert_eq!(store.picture_bitmap_size(pic_id), Some((1080, 607)));

        // Drawing places a PicturePlacement with zero SampleBitmapRgba.
        store.begin_frame();
        assert!(store.place_inline_picture(
            &info.key,
            Rect::new(26, 2, 40, 12),
            0,
            12,
            true,
            false
        ));
        assert_eq!(
            store.picture_placements(),
            &[PicturePlacement {
                id: pic_id,
                anim_id: None,
                x: 26,
                y: 2,
                width: 40,
                height: 12,
                skip: 0,
                total_rows: 12,
                kind: PictureKind::Inline { play_mark: true },
                plays: false,
                gif_badge: false,
            }]
        );
        assert!(store.take_os_requests().is_empty());

        // 2. Canvas creation failure enters 1s -> 2s cooldown and triggers SampleBitmapRgba fallback.
        assert_eq!(
            store.record_picture_failure_at(pic_id, Instant::now()),
            Duration::from_secs(1)
        );
        assert!(store.picture_placements().is_empty());
        store.begin_frame();
        assert!(!store.place_inline_picture(
            &info.key,
            Rect::new(26, 2, 40, 12),
            0,
            12,
            true,
            false
        ));
        assert!(store.inline(&info.key, (40, 12), false).is_none());
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::SampleBitmapRgba {
                id: pic_id,
                max: BROWSER_THUMBNAIL_PIXELS,
            }]
        );
        // Simulate cooldown elapsed -> retry places again; second failure doubles to 2s;
        // success resets retry state.
        store.picture_retries.get_mut(&pic_id).unwrap().retry_at = Some(Instant::now());
        assert!(store.tick());
        store.begin_frame();
        assert!(store.place_inline_picture(
            &info.key,
            Rect::new(26, 2, 40, 12),
            0,
            12,
            true,
            false
        ));
        assert_eq!(
            store.record_picture_failure_at(pic_id, Instant::now()),
            Duration::from_secs(2)
        );
        store.picture_retries.get_mut(&pic_id).unwrap().retry_at = Some(Instant::now());
        assert!(store.tick());
        store.begin_frame();
        assert!(store.place_inline_picture(
            &info.key,
            Rect::new(26, 2, 40, 12),
            0,
            12,
            true,
            false
        ));
        store.on_browser_picture_succeeded(pic_id);
        assert!(store.picture_retries.is_empty());

        // 3. 16 MiB inline bitmap pixel LRU budget evicts oldest unused bitmaps.
        // Each 1024x1024 bitmap is 4 MiB -> 5 bitmaps = 20 MiB > 16 MiB, so oldest evicts.
        let mut lru_ids = Vec::new();
        let mut lru_released = Vec::new();
        for n in 0..5 {
            store.begin_frame();
            let k = format!("mxc://example.org/lru-{n}");
            let img = remote_image(&k, Some((1024, 1024)));
            store.request(&img);
            let _ = store.take_requests();
            store.on_image_bytes(
                &k,
                false,
                vec![1],
                "image/png",
                (1024, 1024),
                (1024, 1024),
                false,
                false,
            );
            let mut id = None;
            for req in store.take_os_requests() {
                match req {
                    OsRequest::DecodeImage { id: d, .. } => id = Some(d),
                    OsRequest::ReleaseImages(ids) => lru_released.extend(ids),
                    _ => {}
                }
            }
            let id = id.unwrap();
            lru_ids.push(id);
            assert!(store.on_browser_image_decoded(id, Ok((1024, 1024))));
            for req in store.take_os_requests() {
                if let OsRequest::ReleaseImages(ids) = req {
                    lru_released.extend(ids);
                }
            }
        }
        // `info.key` (1080x607 ~ 2.6 MiB) + 4x4 MiB = 18.6 MiB -> `info.key` and `lru_ids[0]` evicted.
        assert!(lru_released.contains(&pic_id), "{lru_released:?}");
        assert!(lru_released.contains(&lru_ids[0]), "{lru_released:?}");
        let total_bytes: usize = store.entries.values().map(Entry::bytes).sum();
        assert!(total_bytes <= BROWSER_CACHE_BYTES, "{total_bytes}");

        // 4. Viewer bitmap emits zero SampleBitmapRgba and releases immediately on close_viewer.
        let v_info = remote_image("mxc://example.org/real-viewer", Some((2000, 1500)));
        store.open_viewer(&v_info);
        let v_reqs = store.take_requests();
        assert_eq!(v_reqs[0].max_pixels, Some((1170, 2048)));
        store.on_image_bytes(
            &v_info.key,
            true,
            vec![3, 4],
            "image/jpeg",
            (2000, 1500),
            (1170, 877),
            false,
            false,
        );
        let os_reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: vid, .. }] = os_reqs.as_slice() else {
            panic!("expected viewer DecodeImage");
        };
        let vid = *vid;
        assert!(store.on_browser_image_decoded(vid, Ok((1170, 877))));
        assert!(store.take_os_requests().is_empty());
        store.begin_frame();
        assert!(store.place_viewer_picture(Rect::new(5, 2, 30, 20), false));
        assert_eq!(store.picture_placements().len(), 1);
        assert_eq!(store.picture_placements()[0].kind, PictureKind::Viewer);
        store.close_viewer();
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![vid])]
        );
    }

    #[test]
    fn browser_bitmap_debug_redacts_keys_and_bytes() {
        let ev = crate::matrix::MatrixEvent::ImageBytes {
            key: "mxc://secret.example/private-media-id".into(),
            full: true,
            bytes: vec![0xAA; 1234],
            mime: "image/png",
            original: (4032, 3024),
            target: (480, 360),
            moves: false,
            from_full: false,
        };
        let ev_dbg = format!("{ev:?}");
        assert!(ev_dbg.contains("ImageBytes"), "{ev_dbg}");
        assert!(ev_dbg.contains("bytes_len: 1234"), "{ev_dbg}");
        assert!(ev_dbg.contains("4032x3024"), "{ev_dbg}");
        assert!(ev_dbg.contains("480x360"), "{ev_dbg}");
        assert!(!ev_dbg.contains("secret.example"), "{ev_dbg}");
        assert!(!ev_dbg.contains("private-media-id"), "{ev_dbg}");
        assert!(!ev_dbg.contains("170"), "{ev_dbg}"); // 0xAA

        let req_decode = OsRequest::DecodeImage {
            id: 42,
            bytes: vec![0xBB; 99],
            mime: "image/jpeg",
            original: (640, 480),
            target: (160, 120),
            anim_id: None,
        };
        let dec_dbg = format!("{req_decode:?}");
        assert!(dec_dbg.contains("DecodeImage"), "{dec_dbg}");
        assert!(dec_dbg.contains("bytes_len: 99"), "{dec_dbg}");
        assert!(dec_dbg.contains("image/jpeg"), "{dec_dbg}");
        assert!(!dec_dbg.contains("187"), "{dec_dbg}"); // 0xBB

        let req_blob = OsRequest::StoreAnimBlob {
            anim_id: 44,
            bytes: vec![0xCC; 55],
            mime: "image/gif",
        };
        let blob_dbg = format!("{req_blob:?}");
        assert!(blob_dbg.contains("StoreAnimBlob"), "{blob_dbg}");
        assert!(blob_dbg.contains("bytes_len: 55"), "{blob_dbg}");
        assert!(blob_dbg.contains("image/gif"), "{blob_dbg}");
        assert!(!blob_dbg.contains("204"), "{blob_dbg}"); // 0xCC

        let req_scale = OsRequest::DownscaleAvatar {
            id: 43,
            bytes: vec![0xDD; 77],
            mime: "image/webp",
            original: (2048, 2048),
            crop: true,
        };
        let scale_dbg = format!("{req_scale:?}");
        assert!(scale_dbg.contains("DownscaleAvatar"), "{scale_dbg}");
        assert!(scale_dbg.contains("bytes_len: 77"), "{scale_dbg}");
        assert!(scale_dbg.contains("image/webp"), "{scale_dbg}");
        assert!(scale_dbg.contains("crop: true"), "{scale_dbg}");
        assert!(!scale_dbg.contains("221"), "{scale_dbg}"); // 0xDD

        let req_rel = OsRequest::ReleaseImages(vec![7, 8]);
        let rel_dbg = format!("{req_rel:?}");
        assert!(rel_dbg.contains("ReleaseImages"), "{rel_dbg}");
        assert!(rel_dbg.contains("count: 2"), "{rel_dbg}");
    }

    #[test]
    fn viewer_decode_ok_clears_inline_failed_entry_and_bumps_layout_rev() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

        let info = remote_image("mxc://example.org/retry-inline", Some((800, 600)));
        store.begin_frame();
        store.request(&info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &info.key,
            false,
            vec![1, 2],
            "image/png",
            (800, 600),
            (400, 300),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: inline_id, .. }] = reqs.as_slice() else {
            panic!("expected inline DecodeImage");
        };
        let inline_id = *inline_id;
        assert!(store.on_browser_image_decoded(inline_id, Err("decode failed".into())));
        assert!(matches!(
            store.entries.get(&info.key),
            Some(Entry {
                state: State::Failed(_),
                ..
            })
        ));

        store.open_viewer(&info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &info.key,
            true,
            vec![1, 2, 3],
            "image/png",
            (800, 600),
            (800, 600),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
            panic!("expected viewer DecodeImage");
        };
        let viewer_id = *viewer_id;
        let rev_before = store.layout_rev;
        assert!(store.on_browser_image_decoded(viewer_id, Ok((800, 600))));
        assert!(!store.entries.contains_key(&info.key));
        assert_eq!(store.layout_rev, rev_before + 1);
    }

    #[test]
    fn release_inline_bitmaps_preserves_learned_viewer_avatars_and_emotes() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

        // 1. Ready inline bitmap with learned dimensions.
        let ready_info = remote_image("mxc://example.org/ready-inline", None);
        store.begin_frame();
        store.request(&ready_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &ready_info.key,
            false,
            vec![1],
            "image/png",
            (640, 480),
            (320, 240),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: ready_id, .. }] = reqs.as_slice() else {
            panic!("expected ready inline DecodeImage");
        };
        let ready_id = *ready_id;
        assert!(store.on_browser_image_decoded(ready_id, Ok((320, 240))));
        assert_eq!(store.learned.get(&ready_info.key), Some(&(640, 480)));

        // 2. Pending (in-flight) inline decode.
        let pending_info = remote_image("mxc://example.org/pending-inline", Some((200, 200)));
        store.begin_frame();
        store.request(&pending_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &pending_info.key,
            false,
            vec![2],
            "image/png",
            (200, 200),
            (200, 200),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [
            OsRequest::DecodeImage {
                id: pending_inline_id,
                ..
            },
        ] = reqs.as_slice()
        else {
            panic!("expected pending inline DecodeImage");
        };
        let pending_inline_id = *pending_inline_id;

        // 3. Ready viewer bitmap.
        let viewer_info = remote_image("mxc://example.org/viewer", Some((1200, 900)));
        store.open_viewer(&viewer_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &viewer_info.key,
            true,
            vec![3],
            "image/jpeg",
            (1200, 900),
            (800, 600),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
            panic!("expected viewer DecodeImage");
        };
        let viewer_id = *viewer_id;
        assert!(store.on_browser_image_decoded(viewer_id, Ok((800, 600))));

        // 4. Avatar and emote entries remain intact.
        store.request_avatar("mxc://example.org/av");
        store.emotes.insert(
            "mxc://example.org/em".to_owned(),
            Small {
                state: SmallState::Loading {
                    since: Instant::now(),
                },
                used: store.frame,
                failures: 0,
                timeouts: 0,
            },
        );
        let _ = store.take_os_requests();

        store.release_inline_bitmaps();

        let mut released: Vec<u64> = store
            .take_os_requests()
            .into_iter()
            .flat_map(|req| match req {
                OsRequest::ReleaseImages(ids) => ids,
                _ => Vec::new(),
            })
            .collect();
        released.sort_unstable();
        let mut expected = vec![ready_id, pending_inline_id];
        expected.sort_unstable();
        assert_eq!(released, expected);

        assert!(!store.entries.contains_key(&ready_info.key));
        assert!(!store.pending_decodes.contains_key(&pending_inline_id));
        assert_eq!(store.learned.get(&ready_info.key), Some(&(640, 480)));
        assert!(matches!(
            store.viewer.as_ref().map(|v| &v.state),
            Some(ViewerState::Ready {
                bitmap_id: Some(id),
                ..
            }) if *id == viewer_id
        ));
        assert!(store.avatars.contains_key("mxc://example.org/av"));
        assert!(store.emotes.contains_key("mxc://example.org/em"));
    }

    #[test]
    fn release_inline_bitmaps_drops_in_flight_loading_so_late_image_bytes_are_ignored() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_metrics(9.0, 18.0, 2.0, (800.0, 600.0));

        // 1. Inline image requested (in-flight FetchImage at worker; NOT yet in pending_decodes).
        let fetching = remote_image("mxc://example.org/in-flight-fetch", Some((400, 300)));
        store.begin_frame();
        store.request(&fetching);
        let _ = store.take_requests();
        assert!(store.is_loading(&fetching.key));

        // 2. Queued inline request not yet drained + open viewer request (full = true).
        let queued = remote_image("mxc://example.org/queued-fetch", Some((200, 200)));
        store.request(&queued);
        let viewer = remote_image("mxc://example.org/viewer-loading", Some((800, 600)));
        store.open_viewer(&viewer);

        // Leave the room before worker replies.
        store.release_inline_bitmaps();

        // Queued inline FetchImage was dropped; viewer's full=true FetchImage stayed.
        let reqs = store.take_requests();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].full);
        assert_eq!(reqs[0].key, viewer.key);

        // Both inline State::Loading entries are gone.
        assert!(!store.entries.contains_key(&fetching.key));
        assert!(!store.entries.contains_key(&queued.key));

        // Late MatrixEvent::ImageBytes for the left room is ignored (no DecodeImage emitted).
        store.on_image_bytes(
            &fetching.key,
            false,
            vec![1, 2, 3],
            "image/png",
            (400, 300),
            (320, 240),
            false,
            false,
        );
        assert!(store.take_os_requests().is_empty());
        assert!(store.pending_decodes.is_empty());
        assert!(!store.entries.contains_key(&fetching.key));

        // Late ImageBytes for the still-open viewer still decodes normally.
        store.on_image_bytes(
            &viewer.key,
            true,
            vec![4, 5, 6],
            "image/png",
            (800, 600),
            (800, 600),
            false,
            false,
        );
        assert!(matches!(
            store.take_os_requests().as_slice(),
            [OsRequest::DecodeImage { .. }]
        ));
    }

    #[test]
    fn viewer_generation_increments_on_open_and_step_and_clears_on_close() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let first = remote_image("mxc://example.org/gen-1", Some((400, 300)));
        let second = remote_image("mxc://example.org/gen-2", Some((400, 300)));

        assert_eq!(store.viewer_generation(), None);

        store.open_viewer(&first);
        let g1 = store.viewer_generation().expect("open viewer has gen");
        assert!(g1 >= 1);

        // Stepping to another picture increments the generation immediately.
        store.open_viewer(&second);
        let g2 = store.viewer_generation().expect("stepped viewer has gen");
        assert!(g2 > g1);

        // Stepping to the same media key (e.g. two messages sharing an mxc:// URL) also bumps it.
        store.open_viewer(&second);
        let g3 = store.viewer_generation().expect("re-opened viewer has gen");
        assert!(g3 > g2);

        // Opening a video-without-still entry bumps it too.
        store.open_viewer_without_picture(&first, "no still picture");
        let g4 = store
            .viewer_generation()
            .expect("placeholder viewer has gen");
        assert!(g4 > g3);

        // Closing clears the active generation back to None; reopening continues monotonically.
        store.close_viewer();
        assert_eq!(store.viewer_generation(), None);
        store.open_viewer(&first);
        let g5 = store.viewer_generation().expect("reopened viewer has gen");
        assert!(g5 > g4);
    }

    #[test]
    fn halfblocks_mode_releases_browser_image_bitmap_once_rgba_is_sampled() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);
        store.set_browser_pictures(false); // `images = "halfblocks"`

        // 1. Inline image: decode -> sample RGBA -> releases ImageBitmap immediately.
        let inline_info = remote_image("mxc://example.org/hb-inline", Some((160, 120)));
        store.begin_frame();
        store.request(&inline_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &inline_info.key,
            false,
            vec![1, 2, 3],
            "image/png",
            (160, 120),
            (160, 120),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: inline_id, .. }] = reqs.as_slice() else {
            panic!("expected DecodeImage, got {reqs:?}");
        };
        let inline_id = *inline_id;
        assert!(store.on_browser_image_decoded(inline_id, Ok((160, 120))));
        let _ = store.take_os_requests(); // SampleBitmapRgba

        let rgba = vec![200u8; 4 * 4 * 4];
        assert!(store.on_browser_image_rgba(inline_id, 4, 4, rgba.clone()));
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![inline_id])],
            "halfblocks mode must close inline ImageBitmap right after RGBA sampling"
        );
        // Inline entry remains ready for halfblock rendering without a lingering bitmap_id.
        assert!(matches!(
            store.entries.get(&inline_info.key),
            Some(Entry {
                state: State::Ready {
                    pixels: Some(_),
                    bitmap_id: None,
                    ..
                },
                ..
            })
        ));

        // 2. Viewer image: decode -> sample RGBA -> releases ImageBitmap immediately too.
        let viewer_info = remote_image("mxc://example.org/hb-viewer", Some((480, 360)));
        store.open_viewer(&viewer_info);
        let _ = store.take_requests();
        store.on_image_bytes(
            &viewer_info.key,
            true,
            vec![4, 5, 6],
            "image/png",
            (480, 360),
            (480, 360),
            false,
            false,
        );
        let reqs = store.take_os_requests();
        let [OsRequest::DecodeImage { id: viewer_id, .. }] = reqs.as_slice() else {
            panic!("expected viewer DecodeImage, got {reqs:?}");
        };
        let viewer_id = *viewer_id;
        assert!(store.on_browser_image_decoded(viewer_id, Ok((480, 360))));
        let _ = store.take_os_requests(); // SampleBitmapRgba

        assert!(store.on_browser_image_rgba(viewer_id, 4, 4, rgba));
        assert_eq!(
            store.take_os_requests(),
            vec![OsRequest::ReleaseImages(vec![viewer_id])],
            "halfblocks mode must close viewer ImageBitmap right after RGBA sampling"
        );

        // 3. Leaving a room in halfblocks mode drops sampled inline entries (`L4`) while
        // preserving learned dimensions and any open halfblocks viewer.
        store.release_inline_bitmaps();
        assert!(
            !store.entries.contains_key(&inline_info.key),
            "halfblocks inline sampled entry must be dropped on room leave in the browser"
        );
        assert_eq!(store.learned.get(&inline_info.key), Some(&(160, 120)));
        assert!(
            store.viewer.is_some(),
            "open halfblocks viewer must survive inline room-leave cleanup"
        );
    }

    #[test]
    fn browser_avatar_reencodes_padded_and_animated_formats_to_stay_compact_and_still() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);

        // Compact static PNG <= 64 KiB stores directly without DownscaleAvatar.
        let mut static_png = Vec::new();
        static_png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        static_png.extend_from_slice(&13u32.to_be_bytes());
        static_png.extend_from_slice(b"IHDR");
        static_png.extend_from_slice(&[0u8; 13]);
        static_png.extend_from_slice(&[0u8; 4]);
        static_png.extend_from_slice(&0u32.to_be_bytes());
        static_png.extend_from_slice(b"IDAT");
        static_png.extend_from_slice(&[0u8; 4]);

        let static_url = "mxc://example.org/static-png";
        store.begin_frame();
        assert!(!store.place_avatar(
            static_url,
            Rect::new(2, 1, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        ));
        store.on_avatar_bytes(static_url, static_png, "image/png", (96, 96));
        assert!(
            store.take_os_requests().is_empty(),
            "compact static PNG should bypass DownscaleAvatar"
        );

        // Padded 1x1 PNG over AVATAR_REENCODE_BYTES routes to DownscaleAvatar (M3).
        let padded_url = "mxc://example.org/padded-1x1";
        store.begin_frame();
        let _ = store.place_avatar(
            padded_url,
            Rect::new(2, 2, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        );
        store.on_avatar_bytes(
            padded_url,
            vec![0u8; AVATAR_REENCODE_BYTES + 1],
            "image/png",
            (1, 1),
        );
        assert!(matches!(
            store.take_os_requests().as_slice(),
            [OsRequest::DownscaleAvatar { .. }]
        ));

        // GIF and WebP always route to DownscaleAvatar so animated avatars freeze to frame 0 (L5).
        for (url, mime) in [
            ("mxc://example.org/anim-gif", "image/gif"),
            ("mxc://example.org/anim-webp", "image/webp"),
        ] {
            store.begin_frame();
            let _ = store.place_avatar(url, Rect::new(2, 3, 2, 1), 0, 1, AvatarKind::User, false);
            store.on_avatar_bytes(url, vec![1, 2, 3, 4], mime, (96, 96));
            assert!(
                matches!(
                    store.take_os_requests().as_slice(),
                    [OsRequest::DownscaleAvatar { .. }]
                ),
                "{mime} avatar must route through DownscaleAvatar to freeze animation"
            );
        }

        // APNG (PNG with acTL chunk before IDAT) also routes to DownscaleAvatar (L5).
        let mut apng = Vec::new();
        apng.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        apng.extend_from_slice(&13u32.to_be_bytes());
        apng.extend_from_slice(b"IHDR");
        apng.extend_from_slice(&[0u8; 13]);
        apng.extend_from_slice(&[0u8; 4]);
        apng.extend_from_slice(&8u32.to_be_bytes());
        apng.extend_from_slice(b"acTL");
        apng.extend_from_slice(&[0u8; 8]);
        apng.extend_from_slice(&[0u8; 4]);
        apng.extend_from_slice(&0u32.to_be_bytes());
        apng.extend_from_slice(b"IDAT");
        apng.extend_from_slice(&[0u8; 4]);

        let apng_url = "mxc://example.org/anim-apng";
        store.begin_frame();
        let _ = store.place_avatar(
            apng_url,
            Rect::new(2, 4, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        );
        store.on_avatar_bytes(apng_url, apng, "image/png", (96, 96));
        assert!(matches!(
            store.take_os_requests().as_slice(),
            [OsRequest::DownscaleAvatar { .. }]
        ));
    }

    #[test]
    fn browser_avatar_cache_enforces_byte_budget_below_entry_cap() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);

        // 80 avatars × 60 KiB = 4.8 MiB > BROWSER_AVATAR_BYTES (4 MiB), while 80 < 128 entries.
        // Byte-based LRU eviction must trim the oldest unseen entries down to <= 4 MiB.
        let chunk_size = 60 * 1024;
        for n in 0..80 {
            store.begin_frame();
            let url = format!("mxc://example.org/byte-budget-{n}");
            let _ = store.place_avatar(&url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
            store.on_avatar_bytes(&url, vec![0xFF; chunk_size], "image/jpeg", (96, 96));
        }
        let actual_bytes: usize = store
            .avatar_bytes_by_id
            .values()
            .map(|a| a.bytes.len())
            .sum();
        assert_eq!(store.avatar_bytes_total, actual_bytes);
        assert!(
            actual_bytes <= BROWSER_AVATAR_BYTES,
            "retained avatar bytes ({actual_bytes}) exceeded {BROWSER_AVATAR_BYTES}"
        );
        assert!(
            store.avatar_bytes_by_id.len() < 80,
            "byte eviction should have dropped oldest avatars before hitting 128 entries"
        );

        // Clearing resets the running byte counter cleanly.
        store.clear();
        assert_eq!(store.avatar_bytes_total, 0);
        assert!(store.avatar_bytes_by_id.is_empty());
    }

    /// Discriminates `images N1` store-side cancellation: superseding an avatar rescale or
    /// evicting a `Loading` avatar removes its old id from `pending_avatar_rescales` so
    /// `has_pending_avatar_rescale` returns `false` and the browser shell drops the queued job.
    #[test]
    fn superseded_or_evicted_loading_avatar_clears_pending_rescale_id() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);

        // 1. Supersede: same URL receives a second `DownscaleAvatar` after re-request ->
        //    only the newer id stays pending.
        let dup_url = "mxc://example.org/superseded";
        store.begin_frame();
        let _ = store.place_avatar(
            dup_url,
            Rect::new(2, 1, 2, 1),
            0,
            1,
            AvatarKind::User,
            false,
        );
        store.on_avatar_bytes(dup_url, vec![0xAA; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id: first_id, .. }] = store.take_os_requests()[..] else {
            panic!("expected first DownscaleAvatar");
        };
        assert!(store.has_pending_avatar_rescale(first_id));

        // Second arrival for the same Loading avatar supersedes `first_id`.
        store.on_avatar_bytes(dup_url, vec![0xBB; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id: second_id, .. }] = store.take_os_requests()[..]
        else {
            panic!("expected second DownscaleAvatar");
        };
        assert!(!store.has_pending_avatar_rescale(first_id));
        assert!(store.has_pending_avatar_rescale(second_id));

        // 2. Eviction: filling past `max_avatar_entries()` evicts the oldest Loading avatar
        //    and removes `second_id` from `pending_avatar_rescales`.
        let cap = store.max_avatar_entries();
        for n in 0..=cap {
            store.begin_frame();
            let url = format!("mxc://example.org/fill-{n}");
            let _ = store.place_avatar(&url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
            store.on_avatar_bytes(&url, vec![0xFF; 32], "image/png", (64, 64));
        }
        assert!(
            !store.has_pending_avatar_rescale(second_id),
            "evicting a Loading avatar must clear its pending rescale id"
        );
    }

    /// Discriminates `R3-2`: an avatar downscale job refused by queue overflow or timeout
    /// (`AvatarScaleError::RetryLater`) stays retryable with exponential backoff instead of
    /// becoming permanently `Failed` for the session, while a permanent decode failure
    /// (`AvatarScaleError::Failed`) still stays `Failed`.
    #[test]
    fn avatar_downscale_overflow_and_timeout_stay_retryable_while_decode_error_fails() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        store.set_platform(Platform::Browser);

        let url = "mxc://example.org/overflow-avatar";
        store.begin_frame();
        let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);

        store.on_avatar_bytes(url, vec![0xAA; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id: id1, .. }] = store.take_os_requests()[..] else {
            panic!("expected DownscaleAvatar");
        };
        assert!(store.on_browser_avatar_scaled(id1, Err(AvatarScaleError::RetryLater)));
        assert!(!store.has_pending_avatar_rescale(id1));

        // Immediately after overflow, backoff suppresses re-requesting.
        store.begin_frame();
        let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        assert!(store.take_avatar_requests().is_empty());

        // Expire the retry deadline while the avatar stays off screen: `tick()` wakes
        // exactly ONCE (edge-triggered) so an off-screen avatar does not redraw 4x/s,
        // and the later placement still consumes the due retry and re-requests it.
        let first_wait = match store.avatars.get(url).unwrap().state {
            SmallState::RetryLater { retry_at: Some(at) } => {
                at.saturating_duration_since(Instant::now())
            }
            _ => panic!("expected SmallState::RetryLater with deadline"),
        };
        store.avatars.get_mut(url).unwrap().state = SmallState::RetryLater {
            retry_at: Some(Instant::now() - Duration::from_millis(1)),
        };
        assert!(
            store.tick(),
            "elapsed avatar RetryLater must request one redraw"
        );
        assert!(
            !store.tick(),
            "off-screen elapsed avatar RetryLater must not keep waking subsequent ticks"
        );
        store.begin_frame();
        let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
        assert_eq!(
            store.take_avatar_requests(),
            vec![url.to_owned()],
            "overflow avatar must be requested again after backoff"
        );

        // Second overflow backs off longer (`failures` preserved, ~2 s vs ~1 s), and
        // overflow retries remain uncapped even past `AVATAR_TIMEOUT_RETRIES_MAX`.
        store.on_avatar_bytes(url, vec![0xBB; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id: id2, .. }] = store.take_os_requests()[..] else {
            panic!("expected second DownscaleAvatar");
        };
        assert!(store.on_browser_avatar_scaled(id2, Err(AvatarScaleError::RetryLater)));
        let second_wait = match store.avatars.get(url).unwrap().state {
            SmallState::RetryLater { retry_at: Some(at) } => {
                at.saturating_duration_since(Instant::now())
            }
            _ => panic!("expected second SmallState::RetryLater with deadline"),
        };
        assert!(
            second_wait > first_wait,
            "consecutive RetryLater must double backoff ({first_wait:?} -> {second_wait:?})"
        );
        for _ in 0..5 {
            store.expire_avatar_retry_for_test(url);
            store.begin_frame();
            let _ = store.place_avatar(url, Rect::new(2, 1, 2, 1), 0, 1, AvatarKind::Room, false);
            assert_eq!(store.take_avatar_requests(), vec![url.to_owned()]);
            store.on_avatar_bytes(url, vec![0xBB; 128], "image/gif", (96, 96));
            let [OsRequest::DownscaleAvatar { id, .. }] = store.take_os_requests()[..] else {
                panic!("expected DownscaleAvatar during overflow retries");
            };
            assert!(store.on_browser_avatar_scaled(id, Err(AvatarScaleError::RetryLater)));
            assert!(matches!(
                store.avatars[url].state,
                SmallState::RetryLater { .. }
            ));
        }

        // Decode timeouts (`AvatarScaleError::TimedOut`) retry up to
        // `AVATAR_TIMEOUT_RETRIES_MAX` attempts, then turn permanently `Failed` so a
        // hanging avatar cannot hold the single downscale slot forever.
        let hang_url = "mxc://example.org/hanging-avatar";
        for attempt in 1..=AVATAR_TIMEOUT_RETRIES_MAX {
            store.begin_frame();
            let _ = store.place_avatar(
                hang_url,
                Rect::new(2, 2, 2, 1),
                0,
                1,
                AvatarKind::Room,
                false,
            );
            assert_eq!(
                store.take_avatar_requests(),
                vec![hang_url.to_owned()],
                "attempt {attempt} should request hanging avatar"
            );
            store.on_avatar_bytes(hang_url, vec![0xDD; 128], "image/gif", (96, 96));
            let [OsRequest::DownscaleAvatar { id, .. }] = store.take_os_requests()[..] else {
                panic!("expected DownscaleAvatar on attempt {attempt}");
            };
            assert!(store.on_browser_avatar_scaled(id, Err(AvatarScaleError::TimedOut)));
            if attempt < AVATAR_TIMEOUT_RETRIES_MAX {
                assert!(matches!(
                    store.avatars[hang_url].state,
                    SmallState::RetryLater { retry_at: Some(_) }
                ));
                store.expire_avatar_retry_for_test(hang_url);
            } else {
                assert!(matches!(
                    store.avatars[hang_url].state,
                    SmallState::Failed { .. }
                ));
            }
        }
        // After reaching the timeout cap, the hanging avatar is never fetched again.
        store.begin_frame();
        let _ = store.place_avatar(
            hang_url,
            Rect::new(2, 2, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        );
        assert!(store.take_avatar_requests().is_empty());

        // Permanent decode failure (`AvatarScaleError::Failed`) still stays permanently Failed.
        let bad_url = "mxc://example.org/corrupt-avatar";
        store.begin_frame();
        let _ = store.place_avatar(
            bad_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        );
        let _ = store.take_avatar_requests();
        store.on_avatar_bytes(bad_url, vec![0xCC; 128], "image/gif", (96, 96));
        let [OsRequest::DownscaleAvatar { id: bad_id, .. }] = store.take_os_requests()[..] else {
            panic!("expected DownscaleAvatar for corrupt avatar");
        };
        assert!(store.on_browser_avatar_scaled(bad_id, Err(AvatarScaleError::Failed)));
        assert!(matches!(
            store.avatars[bad_url].state,
            SmallState::Failed { .. }
        ));
        store.avatars.get_mut(bad_url).unwrap().state = SmallState::Failed {
            retry_at: Instant::now() - Duration::from_secs(60),
        };
        store.begin_frame();
        let _ = store.place_avatar(
            bad_url,
            Rect::new(2, 3, 2, 1),
            0,
            1,
            AvatarKind::Room,
            false,
        );
        assert!(store.take_avatar_requests().is_empty());
    }

    /// Discriminates `R3-1` store retry: a picture rejected with `BUSY_DOWNLOAD` is retried
    /// automatically after its cooldown, while ordinary failures are not auto-retried.
    #[test]
    fn busy_picture_download_retries_after_cooldown_while_normal_failure_stays_failed() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let info = ImageInfo {
            key: "mxc://example.org/busy-pic".to_owned(),
            name: "photo.png".to_owned(),
            caption: None,
            size: Some(4096),
            dimensions: Some((100, 100)),
            mime: Some("image/png".to_owned()),
            sticker: false,
            blurhash: None,
            animated: None,
            source: ImageSource::Matrix(Box::new(crate::model::MediaRef {
                full: matrix_sdk::ruma::events::room::MediaSource::Plain(
                    "mxc://example.org/busy-pic".into(),
                ),
                thumbnail: None,
            })),
        };
        store.begin_frame();
        store.request(&info);
        assert_eq!(store.take_requests().len(), 1);

        store.on_loaded(
            &info.key,
            false,
            Err(crate::matrix::BUSY_DOWNLOAD.to_owned()),
        );
        assert_eq!(store.failure(&info.key), Some(crate::matrix::BUSY_DOWNLOAD));
        // Before cooldown expires: not re-requested yet.
        store.begin_frame();
        store.request(&info);
        assert!(store.take_requests().is_empty());

        // Expire busy cooldown while off screen: `tick()` wakes exactly ONCE, then stays
        // quiet on subsequent ticks, and drawing the picture later still triggers the retry.
        store.busy_picture_retries.insert(
            info.key.clone(),
            Some(Instant::now() - Duration::from_millis(1)),
        );
        assert!(store.tick(), "elapsed busy picture retry must wake once");
        assert!(
            !store.tick(),
            "off-screen elapsed busy picture retry must not keep waking subsequent ticks"
        );
        store.begin_frame();
        store.request(&info);
        assert_eq!(store.take_requests().len(), 1);

        // Permanent failure clears busy retry and does not auto-retry.
        store.on_loaded(&info.key, false, Err("could not be loaded".to_owned()));
        assert!(!store.busy_picture_retries.contains_key(&info.key));
        store.begin_frame();
        store.request(&info);
        assert!(store.take_requests().is_empty());
    }

    /// A4-6: A panic on the viewer encoder thread still delivers `EncodeDone { encoded: None }`
    /// so `viewer.encoding` clears and the viewer shows a failure instead of hanging forever.
    #[tokio::test]
    async fn viewer_encoder_thread_panic_clears_encoding_guard() {
        let mut store = ImageStore::new(Graphics::halfblocks());
        let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
        store.set_encoder(sender.clone());
        let img = remote_image("mxc://example.org/viewer-panic", Some((64, 64)));
        store.open_viewer(&img);
        store.on_loaded(&img.key, true, Ok(decoded(64, 64)));

        // Simulate an in-flight encoding spawned via `spawn_viewer_encode` that panics.
        let size = (20, 10);
        store.viewer.as_mut().unwrap().encoding = Some(size);
        super::spawn_viewer_encode(sender, img.key.clone(), size, || {
            panic!("synthetic viewer encoder panic");
        });

        let done = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out waiting for EncodeDone")
            .expect("encoder channel closed");
        assert!(matches!(
            &done,
            EncodeDone::Viewer { key, size: made_for, encoded: None }
                if *key == img.key && *made_for == size
        ));

        store.on_encoded(done);
        assert!(
            store.viewer.as_ref().unwrap().encoding.is_none(),
            "viewer.encoding must clear after encoder panic"
        );
        assert!(matches!(
            store.viewer_content(size, false),
            ViewerContent::Failed(_)
        ));
    }
}
