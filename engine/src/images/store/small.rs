//! A cache of small pictures, used twice: for the pictures of rooms and people
//! ([`super::avatars`]) and for custom emoji ([`super::emotes`]). It knows which are asked
//! for, which are there, when one that failed may be tried again, and which go when there
//! are too many. What sets the two apart stands in their [`Rules`].
//!
//! In a terminal a picture is its decoded pixels, and what was made of them for each size it
//! is drawn at. In the browser it is the compressed file, which the page knows by a number
//! and shows by itself (see [`super::placements`]).

use std::collections::HashMap;
use std::time::Duration;

use super::encoding::{Encoded, encode_avatar, encode_emote};
use super::placements::{BrowserAvatarRetry, browser_avatar_retry_wait};
use super::{ImageStore, REQUEST_TIMEOUT};
use crate::app::OsRequest;
use crate::images::{Decoded, Graphics, Pixels};
use crate::time::Instant;

/// Compressed byte threshold above which a browser avatar is re-encoded to a compact `<= 96×96`
/// static PNG via `OsRequest::DownscaleAvatar` instead of keeping padded original bytes in
/// wasm and `blob:` caches.
pub(super) const AVATAR_REENCODE_BYTES: usize = 64 * 1024;

/// Largest avatar dimension handed directly to browser `<img src="blob:...">` without
/// asynchronous `createImageBitmap` downscaling. Server thumbnails are `96×96`; larger
/// un-thumbnailed fallbacks rescale to `96×96` off wasm linear memory first.
const AVATAR_DIRECT_MAX_SIDE: u32 = 512;

/// Sizes a picture is kept made for at once. A room picture is drawn at two (see
/// [`ImageStore::avatar`]), and one more is spare; a custom emoji at three (in a line, and
/// big in two or three rows). Frames that draw one at more sizes keep them all, until two
/// frames in a row draw fewer.
const SIZES: usize = 3;

/// A picture that failed is fetched again, when it is drawn again, after this long (where
/// that is done at all, see [`Rules::failed_again`]); each failure in a row doubles it, up to
/// [`RETRY_MAX`].
const RETRY_FIRST: Duration = Duration::from_secs(60);

const RETRY_MAX: Duration = Duration::from_secs(30 * 60);

/// What sets room pictures and custom emoji apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rules {
    pub(super) terminal: Limits,
    pub(super) browser: Limits,
    /// How many may be on their way at a time; the others are asked for in later frames.
    /// `None`: as many as are drawn. Then one on its way is dropped like any other when there
    /// are too many, or nothing would limit them.
    pub(super) in_flight: Option<usize>,
    /// Whether one that could not be fetched is asked for again after a pause.
    pub(super) failed_again: bool,
    /// Whether an address has to be one that [`crate::matrix::is_valid_mxc`] takes. That is
    /// also a limit of its length, which not every room picture keeps. What is no address at
    /// all is refused by the library before it asks a server.
    pub(super) only_valid: bool,
    pub(super) shape: Shape,
}

/// How much is kept. What was drawn in the current frame stays, whatever it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Limits {
    pub(super) entries: usize,
    /// The pixels and what was made of them, or the compressed files. `None`: all are so small
    /// that their number is limit enough.
    pub(super) bytes: Option<usize>,
}

/// How a picture that has another shape than its cells gets into them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    /// Cut around its middle, so that it fills them.
    Cut,
    /// Whole, with transparency around it.
    Whole,
}

/// What came of an answer from the worker or from the browser's page.
pub(super) enum Answer {
    /// The picture is there: [`SmallCache::evict`] is to make room for it. After any other
    /// answer there is no more than before, and one that has only failed would be the first to
    /// go, and be asked for again as if it never had.
    Kept,
    /// The page has to scale it first.
    ToScale(OsRequest),
    /// There is no picture, or not yet.
    Failed,
    /// Nothing: it is not waited for (any more).
    Nothing,
}

/// The pictures of one kind.
pub(super) struct SmallCache {
    rules: Rules,
    /// By their `mxc://` address.
    pub(super) items: HashMap<String, Small>,
    /// The addresses asked for since the worker was last told.
    requests: Vec<String>,
    /// The browser's compressed files, by the number of [`SmallState::BrowserReady`]. They go
    /// with their picture.
    pub(super) files: HashMap<u64, BrowserAvatar>,
    /// The bytes of all [`Self::files`].
    pub(super) file_bytes: usize,
    /// Which picture the page is scaling, by the number of the job
    /// ([`OsRequest::DownscaleAvatar`]): one that is too large, padded or moves.
    pub(super) scaling: HashMap<u64, String>,
    /// Changes when a picture arrives or goes, or may be shown again. The lines with custom
    /// emoji are then laid out again, with two cells for the picture or with its name.
    pub(super) rev: u64,
}

impl SmallCache {
    pub(super) fn new(rules: Rules) -> Self {
        Self {
            rules,
            items: HashMap::new(),
            requests: Vec::new(),
            files: HashMap::new(),
            file_bytes: 0,
            scaling: HashMap::new(),
            rev: 0,
        }
    }

    // ----- asking --------------------------------------------------------------------

    /// Makes sure that the pictures drawn in this frame are there or on their way. True if one
    /// was asked for only now: [`Self::evict`] is to make room for it then.
    pub(super) fn request<'a>(
        &mut self,
        urls: impl IntoIterator<Item = &'a str>,
        frame: u64,
    ) -> bool {
        let mut free = self.rules.in_flight.map(|most| {
            let on_their_way = self.items.values().filter(|small| small.on_its_way());
            most.saturating_sub(on_their_way.count())
        });
        let mut asked = false;
        for url in urls {
            let mut known = self.items.get_mut(url);
            if let Some(small) = &mut known {
                small.used = frame;
            }
            if free == Some(0) {
                continue;
            }
            let wanted = match &known {
                Some(small) => small.may_be_asked_for(self.rules.failed_again),
                None => !self.rules.only_valid || crate::matrix::is_valid_mxc(url),
            };
            if !wanted {
                continue;
            }
            let state = SmallState::Loading {
                since: Instant::now(),
            };
            if let Some(small) = known {
                // (What it has failed so far counts on.)
                small.state = state;
            } else {
                let small = Small {
                    state,
                    used: frame,
                    failures: 0,
                    timeouts: 0,
                };
                self.items.insert(url.to_owned(), small);
            }
            self.requests.push(url.to_owned());
            free = free.map(|free| free - 1);
            asked = true;
        }
        asked
    }

    /// Notes that a picture is drawn in this frame, without asking for it.
    pub(super) fn used_in(&mut self, url: &str, frame: u64) {
        if let Some(small) = self.items.get_mut(url) {
            small.used = frame;
        }
    }

    pub(super) fn take_requests(&mut self) -> Vec<String> {
        std::mem::take(&mut self.requests)
    }

    /// Ends the pauses that are over. True if one did: a frame that draws the picture asks for
    /// it again. Only once for each, so that one that is not on screen causes no more frames.
    pub(super) fn wake(&mut self, now: Instant) -> bool {
        let mut woken = false;
        for small in self.items.values_mut() {
            if let SmallState::RetryLater { retry_at } = &mut small.state
                && retry_at.is_some_and(|at| at <= now)
            {
                *retry_at = None;
                woken = true;
            }
        }
        woken
    }

    // ----- arriving ------------------------------------------------------------------

    /// The picture, if an answer for it is still waited for: not after a logout, say.
    fn awaited(&mut self, url: &str) -> Option<&mut Small> {
        self.items
            .get_mut(url)
            .filter(|small| matches!(small.state, SmallState::Loading { .. }))
    }

    /// The worker fetched a picture and decoded it, or could not. In the browser it only says
    /// here what failed; what it has comes by [`Self::on_file`].
    pub(super) fn on_fetched(
        &mut self,
        url: &str,
        result: Result<Decoded, String>,
        frame: u64,
        browser: bool,
    ) -> Answer {
        let Some(small) = self.awaited(url) else {
            return Answer::Nothing;
        };
        match result {
            Ok(_) if browser => Answer::Nothing,
            Ok(decoded) => {
                let state = SmallState::Ready {
                    pixels: decoded.pixels,
                    encoded: Vec::new(),
                };
                small.arrived(state, frame);
                self.rev += 1;
                Answer::Kept
            }
            // What stands in its place stays: the coloured tile, the emoji's name.
            Err(_) => {
                small.fail();
                Answer::Failed
            }
        }
    }

    /// The worker fetched the compressed file of a picture for the browser, and looked at its
    /// head. A compact still one (`<= 512×512`, `<= 64 KiB`) is kept as it is. The page
    /// is to make such a one of any other.
    pub(super) fn on_file(
        &mut self,
        url: &str,
        file: BrowserAvatar,
        original: (u32, u32),
        frame: u64,
        next_id: &mut u64,
        next_job: &mut u64,
    ) -> Answer {
        let fits = self.fits(&file.bytes);
        let Some(small) = self.awaited(url) else {
            return Answer::Nothing;
        };
        if !fits || original.0 == 0 || original.1 == 0 {
            small.fail();
            return Answer::Failed;
        }
        if !needs_browser_avatar_reencode(&file.bytes, file.mime, original) {
            self.keep(url, file, frame, next_id);
            return Answer::Kept;
        }
        // The page has as long for it as the worker had. The file is here, which counts as
        // drawn just as in [`Small::arrived`]: asked for many frames ago, it would be the next
        // to make room, and the page's work and the worker's be lost. It goes, and its job with
        // it, once all others were drawn after this.
        small.used = frame;
        small.state = SmallState::Loading {
            since: Instant::now(),
        };
        let id = count_on(next_job);
        // An older job for the same picture is no longer one, and the page drops it.
        self.scaling.retain(|_, of| of != url);
        self.scaling.insert(id, url.to_owned());
        let BrowserAvatar { bytes, mime } = file;
        Answer::ToScale(OsRequest::DownscaleAvatar {
            id,
            bytes,
            mime,
            original,
            crop: self.rules.shape == Shape::Cut,
        })
    }

    /// The page did one of its jobs ([`Self::scaling`]), or could not.
    pub(super) fn on_scaled(
        &mut self,
        job: u64,
        result: Result<(Vec<u8>, &'static str), AvatarScaleError>,
        frame: u64,
        next_id: &mut u64,
    ) -> Answer {
        let Some(url) = self.scaling.remove(&job) else {
            return Answer::Nothing;
        };
        let result = match result {
            Ok((bytes, _)) if !self.fits(&bytes) => Err(AvatarScaleError::Failed),
            other => other,
        };
        let Some(small) = self.awaited(&url) else {
            return Answer::Nothing;
        };
        match result {
            Ok((bytes, mime)) => {
                self.keep(&url, BrowserAvatar { bytes, mime }, frame, next_id);
                return Answer::Kept;
            }
            Err(AvatarScaleError::RetryLater) => small.put_off(),
            Err(AvatarScaleError::TimedOut) => {
                small.timeouts = small.timeouts.saturating_add(1);
                small.put_off();
                if small.timeouts >= AVATAR_TIMEOUT_RETRIES_MAX {
                    small.fail();
                }
            }
            Err(AvatarScaleError::Failed) => small.fail(),
        }
        Answer::Failed
    }

    /// Whether a file can be kept at all: there is something in it, and it alone is not more
    /// than all of them may be.
    fn fits(&self, bytes: &[u8]) -> bool {
        let most = self.rules.browser.bytes;
        !bytes.is_empty() && most.is_none_or(|most| bytes.len() <= most)
    }

    fn keep(&mut self, url: &str, file: BrowserAvatar, frame: u64, next_id: &mut u64) {
        let Some(small) = self.items.get_mut(url) else {
            return;
        };
        let id = count_on(next_id);
        small.arrived(SmallState::BrowserReady { id }, frame);
        self.file_bytes += file.bytes.len();
        self.files.insert(id, file);
        self.rev += 1;
    }

    // ----- drawing -------------------------------------------------------------------

    /// The decoded pixels, if they are there.
    pub(super) fn pixels(&self, url: &str) -> Option<&Pixels> {
        match &self.items.get(url)?.state {
            SmallState::Ready { pixels, .. } => Some(pixels),
            SmallState::Loading { .. }
            | SmallState::Failed { .. }
            | SmallState::RetryLater { .. }
            | SmallState::BrowserReady { .. } => None,
        }
    }

    /// Makes what the terminal is sent for `cells`, unless it is made. True if it was made only
    /// now: it takes memory, too.
    pub(super) fn make(
        &mut self,
        url: &str,
        cells: (u16, u16),
        graphics: Graphics,
        next_id: &mut u32,
    ) -> bool {
        let Some(Small {
            state: SmallState::Ready { pixels, encoded },
            ..
        }) = self.items.get_mut(url)
        else {
            return false;
        };
        if encoded.iter().any(|made| made.size == cells) {
            return false;
        }
        let id = ImageStore::next_kitty_id(next_id);
        let made = match self.rules.shape {
            Shape::Cut => encode_avatar(pixels, graphics, id, cells),
            Shape::Whole => encode_emote(pixels, graphics, id, cells),
        };
        // A size that cannot be made pushes out none.
        let is_made = made.is_some();
        encoded.extend(made);
        is_made
    }

    /// What was made for `cells`, to be drawn in this frame. `covered` as for
    /// [`ImageStore::inline`].
    pub(super) fn made(
        &mut self,
        url: &str,
        cells: (u16, u16),
        covered: bool,
        frame: u64,
        garbage: &mut Vec<u32>,
    ) -> Option<&mut Encoded> {
        let SmallState::Ready { encoded, .. } = &mut self.items.get_mut(url)?.state else {
            return None;
        };
        let at = encoded.iter().position(|made| made.size == cells)?;
        encoded.get_mut(at)?.drawn = frame;
        encoded.get_mut(at..)?.rotate_left(1);
        // Over the limit, the sizes drawn at longest ago make room, but none drawn in
        // this frame: that one is on the screen, and deleting it would blank it. Nor
        // one drawn in the frame before, which this frame may not have come to yet:
        // a picture drawn at more sizes every frame would otherwise make, send and
        // delete them again each time. As they are in the order drawn, once the first
        // must stay all must; then the picture keeps more, until two frames in a row
        // draw fewer of them.
        while encoded.len() > SIZES
            && encoded
                .first()
                .is_some_and(|oldest| oldest.drawn + 1 < frame)
        {
            ImageStore::discard(garbage, Some(encoded.remove(0)));
        }
        encoded.last_mut().filter(|made| made.shown || !covered)
    }

    /// After a frame: whether the terminal has what was made for `cells`, or never got it
    /// (see [`ImageStore::verify`]). It is made again then, when it is next drawn. True if there
    /// was such a transmission.
    pub(super) fn settle(
        &mut self,
        url: &str,
        cells: (u16, u16),
        kept: bool,
        garbage: &mut Vec<u32>,
    ) -> bool {
        let Some(Small {
            state: SmallState::Ready { encoded, .. },
            ..
        }) = self.items.get_mut(url)
        else {
            return false;
        };
        if let Some(at) = encoded.iter().position(|made| made.size == cells) {
            if !kept {
                ImageStore::discard(garbage, Some(encoded.remove(at)));
            } else if let Some(made) = encoded.get_mut(at) {
                made.shown = true;
            }
        }
        true
    }

    /// The terminal lost what it was sent: all of it is made again when it is next drawn.
    pub(super) fn forget_encoded(&mut self, garbage: &mut Vec<u32>) {
        for small in self.items.values_mut() {
            if let SmallState::Ready { encoded, .. } = &mut small.state {
                ImageStore::discard(garbage, std::mem::take(encoded));
            }
        }
    }

    /// The number by which the browser's page knows a picture, if its file is there.
    pub(super) fn file_id(&self, url: &str) -> Option<u64> {
        let SmallState::BrowserReady { id } = self.items.get(url)?.state else {
            return None;
        };
        self.files.contains_key(&id).then_some(id)
    }

    pub(super) fn has_file(&self, id: u64) -> bool {
        self.files.contains_key(&id)
    }

    /// The compressed file and its type.
    pub(super) fn file(&self, id: u64) -> Option<(&[u8], &'static str)> {
        let file = self.files.get(&id)?;
        Some((file.bytes.as_slice(), file.mime))
    }

    // ----- making room ---------------------------------------------------------------

    /// Keeps the pictures within their limits, dropping those unseen for longest. What was
    /// drawn in this frame stays.
    pub(super) fn evict(
        &mut self,
        frame: u64,
        browser: bool,
        garbage: &mut Vec<u32>,
        retries: &mut HashMap<u64, BrowserAvatarRetry>,
    ) {
        let limits = if browser {
            self.rules.browser
        } else {
            self.rules.terminal
        };
        loop {
            let too_many = self.items.len() > limits.entries;
            if !too_many && limits.bytes.is_none_or(|most| self.bytes() <= most) {
                return;
            }
            let oldest = self
                .items
                .iter()
                .filter(|(_, small)| small.used < frame)
                .filter(|(_, small)| match small.state {
                    SmallState::Ready { .. } | SmallState::BrowserReady { .. } => true,
                    // These take no memory, only a place.
                    SmallState::Failed { .. } | SmallState::RetryLater { .. } => too_many,
                    SmallState::Loading { .. } => too_many && self.rules.in_flight.is_none(),
                })
                .min_by_key(|(_, small)| small.used)
                .map(|(url, _)| url.clone());
            let Some(url) = oldest else { return };
            match self.items.remove(&url).map(|small| small.state) {
                Some(SmallState::Ready { encoded, .. }) => {
                    ImageStore::discard(garbage, encoded);
                    self.rev += 1;
                }
                Some(SmallState::BrowserReady { id }) => {
                    if let Some(file) = self.files.remove(&id) {
                        self.file_bytes = self.file_bytes.saturating_sub(file.bytes.len());
                    }
                    retries.remove(&id);
                    self.rev += 1;
                }
                // The page then drops the job before it decodes anything.
                Some(SmallState::Loading { .. }) => self.scaling.retain(|_, of| *of != url),
                Some(SmallState::Failed { .. } | SmallState::RetryLater { .. }) | None => {}
            }
        }
    }

    /// The memory all of them take.
    fn bytes(&self) -> usize {
        self.file_bytes + self.items.values().map(Small::bytes).sum::<usize>()
    }

    /// Forgets what only the browser has: the files, the pictures they are, the page's jobs.
    pub(super) fn forget_files(&mut self) {
        self.items
            .retain(|_, small| !matches!(small.state, SmallState::BrowserReady { .. }));
        self.files.clear();
        self.file_bytes = 0;
        self.scaling.clear();
    }

    /// Forgets everything, for another account. What the terminal has of it is thrown away
    /// before ([`Self::forget_encoded`]).
    pub(super) fn clear(&mut self) {
        let Self {
            rules: _,
            items,
            requests,
            files,
            file_bytes,
            scaling,
            rev,
        } = self;
        items.clear();
        requests.clear();
        files.clear();
        *file_bytes = 0;
        scaling.clear();
        *rev += 1;
    }
}

/// The next of the numbers that the browser's page is given. Never 0.
fn count_on(next: &mut u64) -> u64 {
    let id = *next;
    *next = next.wrapping_add(1).max(1);
    id
}

/// One small picture.
pub(super) struct Small {
    pub(super) state: SmallState,
    /// The frame it was last drawn in, or arrived in.
    pub(super) used: u64,
    /// How many fetches failed in a row.
    pub(super) failures: u32,
    /// How many browser downscale decode timeouts happened for this avatar in this session.
    pub(super) timeouts: u32,
}

impl Small {
    /// Whether it is to be fetched (again) as it is drawn.
    fn may_be_asked_for(&self, failed_again: bool) -> bool {
        match self.state {
            // One the worker never answered (it restarted) is asked for again.
            SmallState::Loading { .. } => !self.on_its_way(),
            SmallState::RetryLater { retry_at } => retry_at.is_none_or(|at| Instant::now() >= at),
            SmallState::Failed { retry_at } => failed_again && Instant::now() >= retry_at,
            SmallState::Ready { .. } | SmallState::BrowserReady { .. } => false,
        }
    }

    /// It is there. It may have been asked for many frames ago, and room for it is made by
    /// dropping others: gone at once, it would only be fetched again.
    fn arrived(&mut self, state: SmallState, frame: u64) {
        self.state = state;
        self.failures = 0;
        self.timeouts = 0;
        self.used = frame;
    }

    /// The fetch failed: the picture is not asked for again before [`retry_wait`].
    pub(super) fn fail(&mut self) {
        self.failures = self.failures.saturating_add(1);
        self.state = SmallState::Failed {
            retry_at: Instant::now() + retry_wait(self.failures),
        };
    }

    /// The page could not scale it now, and may a little later.
    fn put_off(&mut self) {
        self.failures = self.failures.saturating_add(1);
        self.state = SmallState::RetryLater {
            retry_at: Some(Instant::now() + browser_avatar_retry_wait(self.failures)),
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
    /// word. May be fetched again from `retry_at` on, where [`Rules::failed_again`] says so.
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
        /// One for each size it is drawn at (see [`SIZES`]), the one drawn last at the end.
        encoded: Vec<Encoded>,
    },
    /// Browser-native picture backed by header-checked compressed bytes in
    /// [`SmallCache::files`] (zero `DynamicImage` pixels in wasm memory).
    BrowserReady {
        id: u64,
    },
}

/// What the browser's page asks and tells by a number, whichever of the two caches it is of:
/// the numbers of both come from the same count.
impl ImageStore {
    /// Whether a cached browser avatar or custom emoji `id` is still held in the store
    /// (not evicted or cleared).
    pub fn has_avatar(&self, id: u64) -> bool {
        self.avatars.has_file(id) || self.emotes.has_file(id)
    }

    /// Header-verified compressed bytes and MIME type for an active browser avatar or
    /// custom emoji `id`, or `None` if evicted or unknown. Zero-copy: avoids PNG
    /// re-encoding inside draw.
    pub fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
        self.avatars.file(id).or_else(|| self.emotes.file(id))
    }

    /// Whether `id` still corresponds to an active, non-evicted, non-superseded
    /// `OsRequest::DownscaleAvatar` job (`images N1`).
    pub fn has_pending_avatar_rescale(&self, id: u64) -> bool {
        self.avatars.scaling.contains_key(&id) || self.emotes.scaling.contains_key(&id)
    }

    /// Handles the outcome of [`OsRequest::DownscaleAvatar`] from the browser shell.
    /// Returns `true` when visible avatar state changed and a redraw is due.
    pub fn on_browser_avatar_scaled(
        &mut self,
        id: u64,
        result: Result<(Vec<u8>, &'static str), AvatarScaleError>,
    ) -> bool {
        let next_id = &mut self.next_avatar_id;
        let of_an_emoji = self.emotes.scaling.contains_key(&id);
        let cache = if of_an_emoji {
            &mut self.emotes
        } else {
            &mut self.avatars
        };
        match cache.on_scaled(id, result, self.frame, next_id) {
            Answer::Kept if of_an_emoji => self.evict_emotes(),
            Answer::Kept => self.evict_avatars(),
            Answer::ToScale(_) | Answer::Failed => {}
            Answer::Nothing => return false,
        }
        true
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(SmallCache {
    rules,
    items,
    requests,
    files,
    file_bytes,
    scaling,
    rev,
});

#[cfg(test)]
mod tests;
