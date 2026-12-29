//! The pictures on screen and near it: which are there, which are asked for, and which are
//! dropped when their memory is wanted. This file keeps the pictures of messages, from the
//! request to the cells they are drawn into, and goes through what happens in each frame.
//!
//! The rest by subject: room pictures ([`avatars`]) and custom emoji ([`emotes`]), and what
//! both of them share ([`small`]); the full-window [`viewer`]; the pictures that move
//! ([`playing`]). For the terminal, how pixels become what it draws ([`encoding`]) and what
//! became of that on its way ([`sent`]). For the browser, the bitmaps its page decodes
//! ([`bitmaps`]) and where the page lays them over the cells ([`placements`]).

use std::collections::HashMap;
use std::hash::BuildHasher;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

#[cfg(any(not(target_family = "wasm"), test))]
use tokio::sync::mpsc::UnboundedSender;

use super::blurhash::Previews;
use super::demo::demo_still;
use super::halfblocks::HalfblockGrid;
use super::kitty_cells::KittyCells;
use super::{
    BlurHash, Decoded, Graphics, Pixels, Protocol, Request, STICKER_MAX_CELLS, Slot,
    THUMBNAIL_PIXELS, UNKNOWN_CELLS, browser_bitmap_target, browser_skip_download_reason,
    fit_cells, inline_limit,
};
use crate::app::OsRequest;
use crate::model::{ImageInfo, ImageSource};
use crate::platform::Platform;
use crate::time::Instant;

mod avatars;
mod bitmaps;
mod emotes;
mod encoding;
mod placements;
mod playing;
mod sent;
mod small;
mod viewer;

use bitmaps::{BrowserMetrics, PendingBrowserDecode};
#[cfg(any(not(target_family = "wasm"), test))]
pub(super) use encoding::COMPRESS_ABOVE;
pub use encoding::Encoded;
#[cfg(target_family = "wasm")]
pub use encoding::SlicedProtocol;
use encoding::encode;
#[cfg(not(target_family = "wasm"))]
pub(super) use encoding::{encode_fitted, fit_to_pixels, pixels_of_cells};
use placements::BrowserAvatarRetry;
pub use placements::{AvatarKind, AvatarPlacement, PictureKind, PicturePlacement};
pub(crate) use placements::{BrowserAvatarGuard, SavedAvatarCell};
pub use playing::MotionBadge;
use playing::Playing;
#[cfg(not(target_family = "wasm"))]
pub use playing::{AT_ONCE as ANIMATIONS_AT_ONCE, MOST as ANIMATIONS_MOST};
use sent::Target;
pub use small::AvatarScaleError;
use small::{BrowserAvatar, Small, SmallState};
#[cfg(any(not(target_family = "wasm"), test))]
pub use viewer::EncodeDone;
pub use viewer::{Viewer, ViewerContent};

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
/// Sizes remembered for pictures whose message did not state one.
const LEARNED_ENTRIES: usize = 4096;
/// A request the worker never answered (it restarted) may be made again after this.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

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

/// Retry pause for an inline picture whose download hit [`crate::matrix::BUSY_DOWNLOAD`].
const BUSY_PICTURE_RETRY_DELAY: Duration = Duration::from_secs(10);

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

    fn cache_bytes(&self) -> usize {
        if self.platform.is_browser() {
            BROWSER_CACHE_BYTES
        } else {
            CACHE_BYTES
        }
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
