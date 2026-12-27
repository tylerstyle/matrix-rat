//! The pictures that play between the messages and in the viewer: which ones to ask the
//! frames of, how much memory they may take in the terminal, and when each of them runs.
//!
//! The still picture is shown first, as if nothing moved. Once it has been on screen for
//! a moment its frames are made in the background ([`crate::images::animation`]); the
//! first of them takes the place of the still picture, inside the cell it is drawn into
//! like any other. The later ones go out one by one between the draws
//! ([`ImageStore::next_frame_of_motion`]), and with the last of them the terminal is told
//! to play. From then on it plays by itself, and is only told to stop and to go on
//! ([`ImageStore::motion_commands`]): what is not looked at does not move.
//!
//! An animation lives as long as the picture it was made for: the cache's own rules
//! (eviction, another size, a terminal that lost its pictures) drop the picture's
//! encoding, and an animation whose encoding is gone is dropped with the next frame.
//! Freeing the picture in the terminal frees its frames.

use std::collections::{HashSet, VecDeque};

#[cfg(any(not(target_family = "wasm"), test))]
use super::EncodeDone;
use super::{
    Duration, Encoded, Entry, HashMap, ImageInfo, ImageStore, Instant, LEARNED_ENTRIES,
    REQUEST_TIMEOUT, State, Viewer,
};
use crate::app::OsRequest;
use crate::config::AnimatedImages;
use crate::images::animation::{
    Animation, AnimationRequest, BrowserAnim, BrowserAnimError, BrowserAnimRequest, Job,
    MAX_BYTES_ALL, Refused, Stated,
};
use crate::model::ImageSource;

/// Animations kept at once, playing or not.
pub const MOST: usize = 32;
/// How many are fetched and prepared at once. The worker takes no more either.
pub const AT_ONCE: usize = 2;
/// How long a picture has to be on screen before its frames are asked for: scrolling
/// past a hundred GIFs downloads none of them.
const REST: Duration = Duration::from_millis(200);
/// What could not be loaded, or was painted over on its way to the terminal, is tried
/// again after this long, if it is on screen then.
const RETRY: Duration = Duration::from_secs(60);
/// What changed its size while its frames were made is tried again after this long. Not
/// at once: a picture that is on screen in two sizes would be prepared over and over.
const RETRY_SIZE: Duration = Duration::from_secs(5);

/// Where a picture is shown.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Place {
    key: String,
    /// In the full-window viewer, not between the messages.
    viewer: bool,
}

/// What is known of a picture that may move and does not play.
#[derive(Clone, Copy)]
enum Known {
    /// On screen since then, last seen in that frame. Not asked for yet.
    Seen { since: Instant, frame: u64 },
    Loading {
        since: Instant,
        id: u32,
        /// The frame it was last on screen in.
        seen: u64,
    },
    /// Over the limits at this size.
    TooMuch { size: (u16, u16) },
    /// The others take the memory it needs.
    NoRoom { size: (u16, u16), need: usize },
    Failed {
        /// When it is tried again.
        again: Instant,
    },
}

/// An animation the terminal has, or is being sent.
#[cfg_attr(
    target_family = "wasm",
    expect(
        dead_code,
        reason = "some of it is for the terminal only: the browser plays by itself"
    )
)]
struct Motion {
    place: Place,
    id: u32,
    size: (u16, u16),
    bytes: usize,
    gap: u32,
    /// The first frame, until it takes the place of the still picture.
    first: Option<Encoded>,
    /// The frames that were not sent yet.
    frames: VecDeque<Vec<u8>>,
    /// The terminal got the first frame.
    arrived: bool,
    /// The frame (a draw, that is) it was last on screen in.
    drawn: u64,
    /// It is looked at: on screen in the last draw, with nothing over it, in a window
    /// that has the focus.
    looked_at: bool,
    playing: bool,
}

/// What a picture that can move says about itself in its corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionBadge {
    /// It could play: a click plays it, or it is over the limits.
    Still,
    /// It was asked to play and is on its way.
    Coming,
}

/// Default maximum compressed bytes the browser will retain/fetch for an animated picture
/// on desktop (`10 MiB`). Phones/touch override this to `4 MiB`.
pub const DEFAULT_BROWSER_ANIM_MAX_BYTES: u64 = 10 * 1024 * 1024;

/// The state of all pictures that move.
pub(super) struct Playing {
    mode: AnimatedImages,
    /// The browser's overlay plays them ([`ImageStore::set_browser_animations`]).
    browser: bool,
    /// System `prefers-reduced-motion: reduce`: treats `Auto` like `Click`.
    reduced_motion: bool,
    /// Browser compressed-byte ceiling per animated picture.
    browser_max_bytes: u64,
    motions: Vec<Motion>,
    known: HashMap<Place, Known>,
    /// Pictures whose file was seen to be of a kind that moves, whatever the message
    /// says.
    moving: HashSet<String>,
    /// Pictures that turned out to have one frame.
    still: HashSet<String>,
    /// Pictures whose actual file exceeded `browser_max_bytes`.
    too_large: HashSet<String>,
    /// Inline or viewer pictures for which a browser full-file animated fetch is in flight
    /// or permanently invalid (prevents loops if the file turns out to be still or invalid).
    full_anim_requested: HashSet<String>,
    /// Stable per-key animation IDs used to key compressed `Blob`s in the browser's
    /// `AnimBlobCache`, independent of still `ImageBitmap` IDs.
    anim_ids: HashMap<String, u64>,
    anim_keys: HashMap<u64, String>,
    next_anim_id: u64,
    /// Animation IDs whose compressed `Blob` is currently stored in `AnimBlobCache`.
    browser_anim_ready: HashSet<u64>,
    /// Animation IDs currently carried by an in-flight `OsRequest::DecodeImage`.
    browser_anim_in_decode: HashSet<u64>,
    /// Animation IDs refused insert because pinned visible GIFs fill `AnimBlobCache`,
    /// mapped to the last frame they were drawn on so they retry once room frees or they
    /// leave view and return.
    browser_anim_no_room: HashMap<u64, u64>,
    /// Keys whose animated `<img>` fired `error` during this session (kept on still canvas).
    browser_anim_unplayable: HashSet<String>,
    /// Transient full-file fetch failures awaiting retry after [`RETRY`].
    browser_anim_retry: HashMap<String, Instant>,
    /// Pictures the user started, for "On click".
    started: HashSet<String>,
    requests: Vec<AnimationRequest>,
    browser_requests: Vec<BrowserAnimRequest>,
    rest: Duration,
    most_bytes: usize,
}

impl Default for Playing {
    fn default() -> Self {
        Self {
            mode: AnimatedImages::default(),
            browser: false,
            reduced_motion: false,
            browser_max_bytes: DEFAULT_BROWSER_ANIM_MAX_BYTES,
            motions: Vec::new(),
            known: HashMap::new(),
            moving: HashSet::new(),
            still: HashSet::new(),
            too_large: HashSet::new(),
            full_anim_requested: HashSet::new(),
            anim_ids: HashMap::new(),
            anim_keys: HashMap::new(),
            next_anim_id: 1,
            browser_anim_ready: HashSet::new(),
            browser_anim_in_decode: HashSet::new(),
            browser_anim_no_room: HashMap::new(),
            browser_anim_unplayable: HashSet::new(),
            browser_anim_retry: HashMap::new(),
            started: HashSet::new(),
            requests: Vec::new(),
            browser_requests: Vec::new(),
            rest: REST,
            most_bytes: MAX_BYTES_ALL,
        }
    }
}

impl Playing {
    /// Forgets everything but the settings.
    pub(super) fn clear(&mut self) {
        let Self {
            motions,
            known,
            moving,
            still,
            too_large,
            full_anim_requested,
            anim_ids,
            anim_keys,
            browser_anim_ready,
            browser_anim_in_decode,
            browser_anim_no_room,
            browser_anim_unplayable,
            browser_anim_retry,
            started,
            requests,
            browser_requests,
            mode: _,
            browser: _,
            reduced_motion: _,
            browser_max_bytes: _,
            rest: _,
            most_bytes: _,
            // Counts on.
            next_anim_id: _,
        } = self;
        motions.clear();
        known.clear();
        moving.clear();
        still.clear();
        too_large.clear();
        full_anim_requested.clear();
        anim_ids.clear();
        anim_keys.clear();
        browser_anim_ready.clear();
        browser_anim_in_decode.clear();
        browser_anim_no_room.clear();
        browser_anim_unplayable.clear();
        browser_anim_retry.clear();
        started.clear();
        requests.clear();
        browser_requests.clear();
    }

    /// Clears any pending transient retry deadline and `no_room` mark for `key` (e.g. on
    /// opening the viewer, where hidden chat blobs are no longer pinned).
    pub(super) fn clear_browser_anim_for_viewer(&mut self, key: &str) {
        self.browser_anim_retry.remove(key);
        if let Some(&aid) = self.anim_ids.get(key) {
            self.browser_anim_no_room.remove(&aid);
        }
    }

    /// Ends tracking of an in-flight `DecodeImage` carrying `anim_id`.
    pub(super) fn end_browser_anim_decode(&mut self, anim_id: u64) {
        self.browser_anim_in_decode.remove(&anim_id);
    }

    /// Whether a picture that was only waiting to be looked at for long enough is due.
    pub(super) fn due(&self, frame: u64) -> bool {
        self.loading() < AT_ONCE
            && self.known.values().any(|known| {
                matches!(known, Known::Seen { since, frame: seen }
                    if *seen == frame && since.elapsed() >= self.rest)
            })
    }

    fn loading(&self) -> usize {
        self.known
            .values()
            .filter(|known| {
                matches!(known, Known::Loading { since, .. } if since.elapsed() < REQUEST_TIMEOUT)
            })
            .count()
    }

    fn bytes(&self) -> usize {
        self.motions.iter().map(|motion| motion.bytes).sum()
    }
}

/// Adds a picture to one of the sets. Bounded: when full, only the pictures still in the
/// cache are kept.
fn remember(set: &mut HashSet<String>, entries: &HashMap<String, Entry>, key: &str) {
    if set.len() >= LEARNED_ENTRIES {
        set.retain(|key| entries.contains_key(key));
    }
    set.insert(key.to_owned());
}

/// The encoding shown at a place.
fn encoded_at<'a>(
    entries: &'a HashMap<String, Entry>,
    viewer: Option<&'a Viewer>,
    place: &Place,
) -> Option<&'a Encoded> {
    if place.viewer {
        return viewer
            .filter(|viewer| viewer.info.key == place.key)?
            .encoded
            .as_ref();
    }
    match &entries.get(&place.key)?.state {
        State::Ready { encoded, .. } => encoded.as_ref(),
        State::Loading { .. } | State::Failed(_) => None,
    }
}

/// Whether the picture that a place shows is still kept: what is made for it can be shown.
fn is_there(entries: &HashMap<String, Entry>, viewer: Option<&Viewer>, place: &Place) -> bool {
    if place.viewer {
        return viewer.is_some_and(|viewer| viewer.info.key == place.key);
    }
    let state = entries.get(&place.key).map(|entry| &entry.state);
    matches!(state, Some(State::Ready { .. }))
}

impl ImageStore {
    /// The setting "Animated pictures". What plays stops, and everything may be started
    /// anew.
    pub fn set_animated_images(&mut self, mode: AnimatedImages) {
        if self.playing.mode == mode {
            return;
        }
        self.playing.mode = mode;
        self.drop_motions(|_| true);
        self.playing.known.clear();
        self.playing.started.clear();
        self.playing.requests.clear();
    }

    /// Tells the store that the browser's overlay plays the pictures it is told to
    /// ([`super::PicturePlacement::plays`]). Without it they stand still there, and
    /// nothing says that they could move.
    pub fn set_browser_animations(&mut self, on: bool) {
        self.playing.browser = on;
    }

    /// Mirrors the system `prefers-reduced-motion: reduce` setting. When `true` and the
    /// user chose [`AnimatedImages::Auto`], pictures behave like [`AnimatedImages::Click`]
    /// (still with `" GIF "` badge until clicked/opened). [`AnimatedImages::Off`] stays
    /// off.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        if self.playing.reduced_motion == reduced {
            return;
        }
        self.playing.reduced_motion = reduced;
        self.playing.known.clear();
        self.redraw = true;
    }

    /// Sets the maximum compressed file size (in bytes) the browser will fetch/retain for
    /// animated pictures (`10 MiB` desktop, `4 MiB` touch/coarse).
    pub fn set_browser_animation_limit(&mut self, max_bytes: u64) {
        if self.playing.browser_max_bytes == max_bytes {
            return;
        }
        self.playing.browser_max_bytes = max_bytes;
        self.playing.too_large.clear();
        self.playing.full_anim_requested.clear();
        self.playing.browser_anim_no_room.clear();
        self.playing.browser_anim_retry.clear();
        self.redraw = true;
    }

    /// Effective mode after applying `prefers-reduced-motion: reduce`.
    fn effective_mode(&self) -> AnimatedImages {
        if self.playing.reduced_motion && self.playing.mode == AnimatedImages::Auto {
            AnimatedImages::Click
        } else {
            self.playing.mode
        }
    }

    /// Whether a file of `bytes` fits within the browser's animation byte cap.
    pub(super) fn within_browser_anim_limit(&self, bytes: usize) -> bool {
        bytes as u64 <= self.playing.browser_max_bytes
    }

    /// Returns the stable per-key animation ID for `key`, allocating a fresh non-zero ID
    /// when none exists yet.
    pub(super) fn anim_id_for(&mut self, key: &str) -> u64 {
        if let Some(&id) = self.playing.anim_ids.get(key) {
            return id;
        }
        if self.playing.anim_ids.len() >= LEARNED_ENTRIES {
            let entries = &self.entries;
            let viewer_key = self.viewer.as_ref().map(|v| v.info.key.as_str());
            let ready = &self.playing.browser_anim_ready;
            let in_decode = &self.playing.browser_anim_in_decode;
            let mut dropped = Vec::new();
            self.playing.anim_ids.retain(|k, aid| {
                let keep = entries.contains_key(k)
                    || viewer_key == Some(k.as_str())
                    || ready.contains(aid)
                    || in_decode.contains(aid);
                if !keep {
                    dropped.push(*aid);
                }
                keep
            });
            for aid in dropped {
                self.playing.anim_keys.remove(&aid);
                self.playing.browser_anim_no_room.remove(&aid);
            }
        }
        let id = self.playing.next_anim_id;
        self.playing.next_anim_id = self.playing.next_anim_id.wrapping_add(1).max(1);
        self.playing.anim_ids.insert(key.to_owned(), id);
        self.playing.anim_keys.insert(id, key.to_owned());
        id
    }

    pub(super) fn has_browser_anim_blob(&self, anim_id: u64) -> bool {
        self.playing.browser_anim_ready.contains(&anim_id)
    }

    pub(super) fn is_browser_anim_no_room(&self, anim_id: u64) -> bool {
        self.playing.browser_anim_no_room.contains_key(&anim_id)
    }

    pub(super) fn is_browser_anim_unplayable(&self, key: &str) -> bool {
        self.playing.browser_anim_unplayable.contains(key)
    }

    pub(super) fn begin_browser_anim_decode(&mut self, anim_id: u64) {
        self.playing.browser_anim_in_decode.insert(anim_id);
    }

    pub(super) fn end_browser_anim_decode(&mut self, anim_id: u64) {
        self.playing.end_browser_anim_decode(anim_id);
    }

    /// The browser shell stored the compressed animation `Blob` for `anim_id`.
    pub(crate) fn on_browser_anim_stored(&mut self, anim_id: u64) -> bool {
        if !self.playing.anim_keys.contains_key(&anim_id) {
            return false;
        }
        self.playing.browser_anim_no_room.remove(&anim_id);
        let inserted = self.playing.browser_anim_ready.insert(anim_id);
        if inserted {
            self.redraw = true;
        }
        inserted
    }

    /// The browser shell evicted compressed animation `Blob`s for `anim_ids`.
    pub(crate) fn on_browser_anim_evicted(&mut self, anim_ids: &[u64]) -> bool {
        if anim_ids.is_empty() {
            return false;
        }
        let mut changed = false;
        for &aid in anim_ids {
            changed |= self.playing.browser_anim_ready.remove(&aid);
            self.playing.browser_anim_no_room.remove(&aid);
            if let Some(key) = self.playing.anim_keys.get(&aid) {
                changed |= self.playing.full_anim_requested.remove(key);
            }
        }
        if !self.playing.browser_anim_no_room.is_empty() {
            self.playing.browser_anim_no_room.clear();
            changed = true;
        }
        if changed {
            self.redraw = true;
        }
        changed
    }

    /// The browser shell refused storing `anim_id` because pinned visible GIFs fill the
    /// animation cache. Keeps the `" GIF "` badge until room frees or the picture leaves
    /// view and returns.
    pub(crate) fn on_browser_anim_no_room(&mut self, anim_id: u64) -> bool {
        if !self.playing.anim_keys.contains_key(&anim_id) {
            return false;
        }
        self.playing.browser_anim_ready.remove(&anim_id);
        let prev = self
            .playing
            .browser_anim_no_room
            .insert(anim_id, self.frame);
        if let Some(key) = self.playing.anim_keys.get(&anim_id) {
            self.playing.full_anim_requested.remove(key);
        }
        if prev.is_none() {
            self.redraw = true;
            true
        } else {
            false
        }
    }

    /// The browser shell's animated `<img>` fired `error` for `anim_id`: drop readiness
    /// and mark the key unplayable for the session so it stays on its still `<canvas>`.
    pub(crate) fn on_browser_anim_failed(&mut self, anim_id: u64) -> bool {
        self.playing.browser_anim_ready.remove(&anim_id);
        self.playing.browser_anim_no_room.remove(&anim_id);
        self.playing.browser_anim_in_decode.remove(&anim_id);
        let Some(key) = self.playing.anim_keys.get(&anim_id).cloned() else {
            return false;
        };
        self.playing.full_anim_requested.remove(&key);
        self.playing.browser_anim_retry.remove(&key);
        remember(
            &mut self.playing.browser_anim_unplayable,
            &self.entries,
            &key,
        );
        self.redraw = true;
        true
    }

    /// Remembers a picture whose actual file exceeded the browser's animation byte cap.
    pub(super) fn note_browser_too_large(&mut self, key: &str) {
        remember(&mut self.playing.too_large, &self.entries, key);
    }

    /// Remembers a picture whose full file turned out to have no animation.
    pub(super) fn note_still(&mut self, key: &str) {
        remember(&mut self.playing.still, &self.entries, key);
    }

    /// Whether pictures can play here at all.
    pub fn can_play(&self) -> bool {
        self.graphics.animates() || self.browser_pictures() && self.playing.browser
    }

    /// The file of this picture was read: it is of a kind that can move, or it is not.
    pub(super) fn note_moves(&mut self, key: &str, moves: bool) {
        if moves {
            remember(&mut self.playing.moving, &self.entries, key);
        }
    }

    /// What is known about whether a picture moves: from its message, from its file, and
    /// from trying.
    fn motion_of(&self, info: &ImageInfo) -> Stated {
        if info.animated == Some(false) || self.playing.still.contains(&info.key) {
            return Stated::Still;
        }
        if self.playing.moving.contains(&info.key) {
            return Stated::Moves;
        }
        Stated::of(info)
    }

    /// Whether a click on this picture (or its key) plays it, instead of opening the
    /// viewer.
    pub fn plays_on_click(&self, info: &ImageInfo) -> bool {
        let refused =
            || {
                let place = Place {
                    key: info.key.clone(),
                    viewer: false,
                };
                matches!(
                    self.playing.known.get(&place),
                    Some(Known::TooMuch { .. } | Known::NoRoom { .. })
                ) || (self.browser_pictures()
                    && self.playing.browser
                    && (self.playing.too_large.contains(&info.key)
                        || self.playing.browser_anim_unplayable.contains(&info.key)
                        || self.playing.anim_ids.get(&info.key).is_some_and(|aid| {
                            self.playing.browser_anim_no_room.contains_key(aid)
                        })
                        || info
                            .size
                            .is_some_and(|bytes| bytes > self.playing.browser_max_bytes)))
            };
        let retry_waiting = self.browser_pictures()
            && self.playing.browser
            && self.playing.browser_anim_retry.contains_key(&info.key);
        self.effective_mode() == AnimatedImages::Click
            && self.can_play()
            && (!self.playing.started.contains(&info.key) || retry_waiting)
            && self.motion_of(info) == Stated::Moves
            && !refused()
    }

    /// Plays the picture a click asked for, once it is drawn next. False if it plays
    /// already, or cannot: the click opens the viewer then.
    pub fn start_on_click(&mut self, info: &ImageInfo) -> bool {
        if !self.plays_on_click(info) {
            return false;
        }
        remember(&mut self.playing.started, &self.entries, &info.key);
        self.playing.browser_anim_retry.remove(&info.key);
        self.playing.known.remove(&Place {
            key: info.key.clone(),
            viewer: false,
        });
        true
    }

    /// Whether the picture is to play where it is shown.
    fn wanted(&self, info: &ImageInfo, viewer: bool) -> bool {
        match self.effective_mode() {
            AnimatedImages::Auto => true,
            // Opening the viewer is a click of its own.
            AnimatedImages::Click => viewer || self.playing.started.contains(&info.key),
            AnimatedImages::Off => false,
        }
    }

    /// Tells the browser's overlay whether the picture placed last is to play, whether
    /// it should display the `" GIF "` badge, assigns its stable `anim_id`, and (for
    /// thumbnailed inline or viewer animations) schedules at most one debounced full-file
    /// fetch (`0 ms` when clicked or opened in the viewer).
    pub fn set_last_picture_plays(&mut self, info: &ImageInfo, viewer: bool) {
        let motion = self.motion_of(info);
        let browser_mode = self.browser_pictures() && self.playing.browser;
        let over_limit = browser_mode
            && (self.playing.too_large.contains(&info.key)
                || info
                    .size
                    .is_some_and(|bytes| bytes > self.playing.browser_max_bytes));
        let unplayable = browser_mode && self.playing.browser_anim_unplayable.contains(&info.key);
        let active_mode = self.can_play() && self.effective_mode() != AnimatedImages::Off;
        let wanted = self.wanted(info, viewer);
        let anim_id = (browser_mode && motion != Stated::Still && !unplayable)
            .then(|| self.anim_id_for(&info.key));
        let has_blob = anim_id.is_some_and(|aid| self.playing.browser_anim_ready.contains(&aid));
        let in_decode =
            anim_id.is_some_and(|aid| self.playing.browser_anim_in_decode.contains(&aid));
        let plays = if browser_mode {
            active_mode
                && !over_limit
                && !unplayable
                && wanted
                && motion != Stated::Still
                && has_blob
        } else {
            active_mode && !over_limit && wanted && motion != Stated::Still
        };
        let gif_badge = !viewer && active_mode && !unplayable && motion == Stated::Moves && !plays;
        if let Some(placed) = self.picture_placements.last_mut() {
            placed.anim_id = anim_id;
            placed.plays = plays;
            placed.gif_badge = gif_badge;
        }
        // Keep `no_room` while continuously on screen; once the picture leaves view for at
        // least one frame, allow retrying when it scrolls back into view.
        if let Some(aid) = anim_id
            && let Some(last_seen) = self.playing.browser_anim_no_room.get_mut(&aid)
        {
            if last_seen.saturating_add(1) >= self.frame {
                *last_seen = self.frame;
            } else {
                self.playing.browser_anim_no_room.remove(&aid);
            }
        }
        let no_room =
            anim_id.is_some_and(|aid| self.playing.browser_anim_no_room.contains_key(&aid));
        if browser_mode
            && active_mode
            && !over_limit
            && !unplayable
            && wanted
            && motion != Stated::Still
            && !has_blob
            && !in_decode
            && !no_room
            && !self.playing.full_anim_requested.contains(&info.key)
            && matches!(&info.source, ImageSource::Matrix(_))
        {
            self.maybe_request_browser_full_anim(info, viewer);
        }
    }

    /// Marks the browser picture placement just added as a bridged looping GIF video
    /// thumbnail (`fi.mau.gif == true`): never auto-played as an `<img>`, shows `" GIF "`
    /// instead of `" ▶ "`.
    pub fn set_last_picture_gif_badge(&mut self) {
        if let Some(placed) = self.picture_placements.last_mut() {
            placed.anim_id = None;
            placed.plays = false;
            placed.gif_badge = true;
        }
    }

    /// Schedules at most one debounced (`REST = 200 ms`, immediate on explicit click or
    /// when opened in the viewer) full-file animated fetch for a picture whose thumbnail
    /// did not move.
    fn maybe_request_browser_full_anim(&mut self, info: &ImageInfo, viewer: bool) {
        let ImageSource::Matrix(media) = &info.source else {
            return;
        };
        let clicked = viewer || self.effective_mode() == AnimatedImages::Click;
        if self
            .playing
            .browser_anim_retry
            .get(&info.key)
            .is_some_and(|&again| Instant::now() < again)
        {
            return;
        }
        let place = Place {
            key: info.key.clone(),
            viewer,
        };
        let frame = self.frame;
        let since = match self.playing.known.get(&place).copied() {
            Some(Known::Seen { since, frame: seen }) if seen + 1 >= frame => since,
            _ => Instant::now(),
        };
        if clicked || since.elapsed() >= self.playing.rest {
            self.playing.known.remove(&place);
            self.playing.browser_anim_retry.remove(&info.key);
            remember(
                &mut self.playing.full_anim_requested,
                &self.entries,
                &info.key,
            );
            self.playing.browser_requests.push(BrowserAnimRequest {
                key: info.key.clone(),
                media: media.clone(),
                size: info.size,
                max_bytes: self.playing.browser_max_bytes,
            });
        } else {
            self.playing
                .known
                .insert(place, Known::Seen { since, frame });
            self.forget_known();
        }
    }

    /// Drains queued browser full-file animated fetches for the worker.
    pub fn take_browser_anim_requests(&mut self) -> Vec<BrowserAnimRequest> {
        std::mem::take(&mut self.playing.browser_requests)
    }

    /// Handles the outcome of [`crate::matrix::MatrixCmd::FetchBrowserAnim`].
    pub(crate) fn on_browser_anim(
        &mut self,
        key: &str,
        result: Result<BrowserAnim, BrowserAnimError>,
    ) {
        match result {
            Ok(anim) if !anim.moves => {
                self.playing.browser_anim_retry.remove(key);
                self.note_still(key);
                self.redraw = true;
            }
            Ok(anim) => {
                self.playing.browser_anim_retry.remove(key);
                if !self.within_browser_anim_limit(anim.bytes.len()) {
                    self.note_browser_too_large(key);
                    self.redraw = true;
                    return;
                }
                if self.playing.browser_anim_unplayable.contains(key) {
                    return;
                }
                self.note_moves(key, true);
                let anim_id = self.anim_id_for(key);
                self.bitmap_requests.push(OsRequest::StoreAnimBlob {
                    anim_id,
                    bytes: anim.bytes,
                    mime: anim.mime,
                });
                self.redraw = true;
            }
            Err(BrowserAnimError::TooLarge) => {
                self.playing.browser_anim_retry.remove(key);
                self.note_browser_too_large(key);
                self.redraw = true;
            }
            Err(BrowserAnimError::Invalid) => {
                // Bad header cannot change: keep `key` in `full_anim_requested` for the session.
                self.playing.browser_anim_retry.remove(key);
            }
            Err(BrowserAnimError::Transient) => {
                // Timeout / busy / network: retry after RETRY (or immediately on click/viewer).
                self.playing.full_anim_requested.remove(key);
                if self.playing.browser_anim_retry.len() >= LEARNED_ENTRIES {
                    let entries = &self.entries;
                    self.playing
                        .browser_anim_retry
                        .retain(|k, _| entries.contains_key(k));
                }
                self.playing
                    .browser_anim_retry
                    .insert(key.to_owned(), Instant::now() + RETRY);
            }
        }
    }

    /// Puts the first frame of an animation that is ready into the place of the still
    /// picture, just before that is drawn at `size`. `covered`: something may be drawn
    /// on top in this frame, so nothing new may be transmitted.
    pub fn place_first_frame(&mut self, key: &str, viewer: bool, size: (u16, u16), covered: bool) {
        let Some(at) = self.playing.motions.iter().position(|motion| {
            motion.first.is_some() && motion.place.viewer == viewer && motion.place.key == key
        }) else {
            return;
        };
        let place = if viewer {
            self.viewer
                .as_mut()
                .filter(|open| open.info.key == key)
                .map(|open| &mut open.encoded)
        } else {
            match self.entries.get_mut(key).map(|entry| &mut entry.state) {
                Some(State::Ready { encoded, .. }) => Some(encoded),
                _ => None,
            }
        };
        let fits = self
            .playing
            .motions
            .get(at)
            .is_some_and(|motion| motion.size == size);
        let Some(place) = place.filter(|_| fits) else {
            // The window changed its size meanwhile, or the picture is gone: its frames
            // were made for nothing. Nothing of them was sent.
            let motion = self.playing.motions.remove(at);
            let again = Instant::now() + RETRY_SIZE;
            let known = Known::Failed { again };
            self.playing.known.insert(motion.place, known);
            return;
        };
        if covered {
            return;
        }
        if let Some(motion) = self.playing.motions.get_mut(at) {
            Self::discard(&mut self.garbage, place.take());
            *place = motion.first.take();
        }
    }

    /// Called for a picture that was just drawn at `size`: keeps its animation running, or
    /// sees to it that it gets one. Returns what its corner should say.
    pub fn motion_drawn(
        &mut self,
        info: &ImageInfo,
        viewer: bool,
        size: (u16, u16),
        covered: bool,
    ) -> Option<MotionBadge> {
        if !self.graphics.animates() || self.playing.mode == AnimatedImages::Off {
            return None;
        }
        let moves = self.motion_of(info);
        if moves == Stated::Still {
            return None;
        }
        let place = Place {
            key: info.key.clone(),
            viewer,
        };
        let frame = self.frame;
        // Between the messages only: the viewer has its frame around it to say things.
        let badge = |badge| (!viewer && moves == Stated::Moves).then_some(badge);
        let clicked = self.effective_mode() == AnimatedImages::Click;
        let coming = if clicked {
            badge(MotionBadge::Coming)
        } else {
            None
        };
        if let Some(motion) = self
            .playing
            .motions
            .iter_mut()
            .find(|motion| motion.place == place)
        {
            motion.drawn = frame;
            return coming.filter(|_| !motion.playing);
        }
        if !self.wanted(info, viewer) {
            return badge(MotionBadge::Still);
        }
        if let Some(Known::Loading { seen, .. }) = self.playing.known.get_mut(&place) {
            *seen = frame;
        }
        let known = self.playing.known.get(&place).copied();
        let since = match known {
            Some(Known::TooMuch { size: at }) if at == size => return badge(MotionBadge::Still),
            Some(Known::NoRoom { size: at, need }) if at == size && !self.has_room(need) => {
                return badge(MotionBadge::Still);
            }
            Some(Known::Failed { again }) if Instant::now() < again => {
                return badge(MotionBadge::Still);
            }
            Some(Known::Loading { since, .. }) if since.elapsed() < REQUEST_TIMEOUT => {
                return coming;
            }
            // On screen since the draw before this one, at the latest.
            Some(Known::Seen { since, frame: seen }) if seen + 1 >= frame => since,
            _ => Instant::now(),
        };
        if covered {
            // Nothing new is sent now, and nobody looks at it: it starts to be looked at
            // when that is gone, with the draw that takes it away.
            self.playing.known.remove(&place);
            return coming;
        }
        self.playing.known.insert(
            place.clone(),
            Known::Seen {
                since,
                frame: self.frame,
            },
        );
        self.forget_known();
        // The still picture first: it is what is looked at until the rest is there.
        let shown = encoded_at(&self.entries, self.viewer.as_ref(), &place)
            .is_some_and(|encoded| encoded.shown && encoded.size == size);
        // What was clicked, or opened, is not scrolled past.
        let rested = viewer || clicked || since.elapsed() >= self.playing.rest;
        if shown && rested && self.playing.loading() < AT_ONCE {
            self.ask_for_motion(info, place, size);
        }
        coming
    }

    /// How many of its rows the picture covers completely, drawn at `size`. `None` if it is
    /// not there.
    pub fn rows_covered(&self, key: &str, size: (u16, u16)) -> Option<u16> {
        match &self.entries.get(key)?.state {
            State::Ready { pixels, .. } => {
                let pixels = pixels.as_ref()?;
                let pixels = (pixels.width(), pixels.height());
                Some(crate::images::rows_covered(
                    pixels,
                    self.graphics.font,
                    size,
                ))
            }
            State::Loading { .. } | State::Failed(_) => None,
        }
    }

    fn ask_for_motion(&mut self, info: &ImageInfo, place: Place, size: (u16, u16)) {
        if info
            .size
            .is_some_and(|bytes| bytes > crate::images::MAX_DOWNLOAD)
        {
            self.playing.known.insert(place, Known::TooMuch { size });
            return;
        }
        let id = self.fresh_id();
        self.playing.known.insert(
            place.clone(),
            Known::Loading {
                since: Instant::now(),
                id,
                seen: self.frame,
            },
        );
        let job = Job {
            id,
            size,
            graphics: self.graphics,
        };
        match &info.source {
            ImageSource::Matrix(media) => self.playing.requests.push(AnimationRequest {
                key: place.key,
                media: media.clone(),
                size: info.size,
                viewer: place.viewer,
                job,
            }),
            ImageSource::Demo => self.prepare_demo(place, job),
        }
    }

    /// The demo has no worker: its frames are made here, on a thread like the viewer's.
    #[cfg(any(not(target_family = "wasm"), test))]
    fn prepare_demo(&mut self, place: Place, job: Job) {
        let Place { key, viewer } = place;
        let file = key.clone();
        let work = move || {
            let file = crate::images::demo::demo_animation(&file);
            crate::images::prepare_animation(&file, job).map(Box::new)
        };
        match self.encoder.clone() {
            Some(sender) => {
                std::thread::spawn(move || {
                    let result = crate::crash::catch_unwind_sync(work).unwrap_or_else(|_| {
                        tracing::warn!("animation encoder panicked");
                        Err(Refused::Failed)
                    });
                    let _ = sender.send(EncodeDone::Animation {
                        key,
                        viewer,
                        job,
                        result,
                    });
                });
            }
            None => {
                self.on_animation(&key, viewer, job, work());
            }
        }
    }

    #[cfg(all(target_family = "wasm", not(test)))]
    fn prepare_demo(&mut self, _place: Place, _job: Job) {}

    /// The frames asked for since the last call, for the worker.
    pub fn take_animation_requests(&mut self) -> Vec<AnimationRequest> {
        std::mem::take(&mut self.playing.requests)
    }

    /// The frames of a picture are ready, or there will be none. Returns why, if the user
    /// had asked for it to play.
    pub(crate) fn on_animation(
        &mut self,
        key: &str,
        viewer: bool,
        job: Job,
        result: Result<Box<Animation>, Refused>,
    ) -> Option<Refused> {
        let Job { id, size, .. } = job;
        let place = Place {
            key: key.to_owned(),
            viewer,
        };
        // Not asked for any more (another account, another setting), or asked for again.
        // Nothing of it was sent.
        let seen = match self.playing.known.get(&place) {
            Some(Known::Loading {
                id: asked, seen, ..
            }) if *asked == id => *seen,
            _ => return None,
        };
        let refused = match result {
            Ok(_) if !is_there(&self.entries, self.viewer.as_ref(), &place) => {
                // The picture went while its frames were made: no other has to go for them.
                self.playing.known.remove(&place);
                return None;
            }
            Ok(animation) => {
                let need = animation.bytes;
                if self.make_room(need, viewer, seen) {
                    self.playing.known.remove(&place);
                    self.playing.motions.push(Motion {
                        place,
                        id,
                        size,
                        bytes: need,
                        gap: animation.gap,
                        first: Some(animation.first),
                        frames: animation.frames,
                        arrived: false,
                        drawn: seen,
                        looked_at: false,
                        playing: false,
                    });
                    return None;
                }
                self.playing
                    .known
                    .insert(place, Known::NoRoom { size, need });
                Refused::NoRoom
            }
            Err(why) => {
                self.playing.known.remove(&place);
                match why {
                    Refused::Still => {
                        remember(&mut self.playing.still, &self.entries, key);
                    }
                    Refused::TooMuch | Refused::NoRoom => {
                        self.playing.known.insert(place, Known::TooMuch { size });
                    }
                    Refused::Failed => {
                        let again = Instant::now() + RETRY;
                        self.playing.known.insert(place, Known::Failed { again });
                    }
                }
                why
            }
        };
        (!viewer && self.playing.started.contains(key)).then_some(refused)
    }

    /// Whether `need` bytes fit, once what was not on screen in the last draw is dropped.
    fn has_room(&self, need: usize) -> bool {
        let stay = |motion: &&Motion| motion.drawn + 1 >= self.frame;
        let staying = self.playing.motions.iter().filter(stay);
        staying.clone().count() < MOST
            && staying.map(|motion| motion.bytes).sum::<usize>() + need <= self.playing.most_bytes
    }

    /// Drops animations until `need` more bytes fit, for a picture last on screen in the
    /// frame `seen`: those unseen for longer than that, the one unseen for longest first.
    /// For the viewer also those behind it. False if that is not enough; nothing is dropped
    /// then.
    fn make_room(&mut self, need: usize, viewer: bool, seen: u64) -> bool {
        let may_go = |motion: &Motion| motion.drawn < seen || viewer && !motion.place.viewer;
        let staying = self.playing.motions.iter().filter(|motion| !may_go(motion));
        if staying.clone().count() >= MOST
            || staying.map(|motion| motion.bytes).sum::<usize>() + need > self.playing.most_bytes
        {
            return false;
        }
        while self.playing.motions.len() >= MOST
            || self.playing.bytes() + need > self.playing.most_bytes
        {
            let Some(id) = self
                .playing
                .motions
                .iter()
                .filter(|motion| may_go(motion))
                .min_by_key(|motion| motion.drawn)
                .map(|motion| motion.id)
            else {
                return false;
            };
            self.drop_motions(|motion| motion.id == id);
        }
        true
    }

    /// Drops animations, and the pictures they are part of: those are made anew, still,
    /// when they are next drawn.
    fn drop_motions(&mut self, which: impl Fn(&Motion) -> bool) {
        for motion in self.playing.motions.extract_if(.., |motion| which(motion)) {
            let encoded = if motion.place.viewer {
                self.viewer.as_mut().map(|viewer| &mut viewer.encoded)
            } else {
                match self
                    .entries
                    .get_mut(&motion.place.key)
                    .map(|entry| &mut entry.state)
                {
                    Some(State::Ready { encoded, .. }) => Some(encoded),
                    _ => None,
                }
            };
            if let Some(encoded) = encoded
                && encoded
                    .as_ref()
                    .is_some_and(|encoded| encoded.kitty_id == Some(motion.id))
            {
                Self::discard(&mut self.garbage, encoded.take());
            }
        }
    }

    /// Forgets the animations whose picture is gone: dropped by the cache, made for
    /// another size, or painted over before the terminal got it. What the terminal has of
    /// them was put with the garbage when that happened.
    pub(super) fn settle_motions(&mut self) {
        let (entries, viewer) = (&self.entries, self.viewer.as_ref());
        let Playing { motions, known, .. } = &mut self.playing;
        let mut painted_over = false;
        motions.retain_mut(|motion| {
            if motion.first.is_some() {
                // Nothing was sent. It waits for its place to be drawn.
                return is_there(entries, viewer, &motion.place);
            }
            let encoded = encoded_at(entries, viewer, &motion.place)
                .filter(|encoded| encoded.kitty_id == Some(motion.id));
            if let Some(encoded) = encoded {
                motion.arrived |= encoded.shown;
                return true;
            }
            if !motion.arrived {
                // Tried again, but not at once: what is drawn there may stay for a while.
                let again = Instant::now() + RETRY;
                known.insert(motion.place.clone(), Known::Failed { again });
                painted_over = true;
            }
            false
        });
        // The still picture is to be there again.
        self.redraw |= painted_over;
    }

    fn forget_known(&mut self) {
        if self.playing.known.len() > LEARNED_ENTRIES {
            let entries = &self.entries;
            self.playing.known.retain(|place, known| {
                matches!(known, Known::Loading { .. }) || entries.contains_key(&place.key)
            });
        }
    }
}

/// What the terminal is told. The browser plays by itself.
#[cfg(any(not(target_family = "wasm"), test))]
impl ImageStore {
    /// Tells the terminal which pictures play from now on and which stop, after a draw.
    /// `watched`: the window has the focus. `covered`: something lies over the chat;
    /// `viewer_covered`: something lies over the viewer.
    pub fn motion_commands(
        &mut self,
        watched: bool,
        covered: bool,
        viewer_covered: bool,
    ) -> String {
        self.settle_motions();
        let frame = self.frame;
        let mut out = String::new();
        for motion in &mut self.playing.motions {
            let covered = if motion.place.viewer {
                viewer_covered
            } else {
                covered
            };
            motion.looked_at = motion.arrived && motion.drawn == frame && watched && !covered;
            let play = motion.looked_at && motion.frames.is_empty();
            if play != motion.playing {
                motion.playing = play;
                out.push_str(&if play { go(motion.id) } else { stop(motion.id) });
            }
        }
        out
    }

    /// Whether something moves, or is being sent to: the terminal has to hear of it when
    /// nobody looks any more.
    pub fn in_motion(&self) -> bool {
        self.playing.motions.iter().any(|motion| motion.looked_at)
    }

    /// Whether a frame waits to be sent for a picture that is looked at.
    pub fn has_frame_of_motion(&self) -> bool {
        self.playing
            .motions
            .iter()
            .any(|motion| motion.looked_at && !motion.frames.is_empty())
    }

    /// The next frame to send, for a picture that is looked at; with the last one of a
    /// picture, the word to play it.
    pub fn next_frame_of_motion(&mut self) -> Option<Vec<u8>> {
        self.settle_motions();
        let motion = self
            .playing
            .motions
            .iter_mut()
            .find(|motion| motion.looked_at && !motion.frames.is_empty())?;
        let mut frame = motion.frames.pop_front()?;
        if motion.frames.is_empty() {
            motion.frames = VecDeque::new();
            motion.playing = true;
            // How long the first frame is shown could not be said when it was sent.
            let (id, gap) = (motion.id, motion.gap);
            frame.extend(format!("\x1b_Ga=a,q=2,i={id},r=1,z={gap}\x1b\\").into_bytes());
            frame.extend(go(id).into_bytes());
        }
        Some(frame)
    }

    /// The ids of the pictures that have frames in the terminal, or are about to: what is
    /// deleted there if the app crashes.
    pub fn ids_in_motion(&self) -> impl Iterator<Item = u32> + '_ {
        self.playing
            .motions
            .iter()
            .filter(|motion| motion.first.is_none())
            .map(|motion| motion.id)
    }
}

/// Plays picture `id` from where it stopped, over and over.
#[cfg(any(not(target_family = "wasm"), test))]
fn go(id: u32) -> String {
    format!("\x1b_Ga=a,q=2,i={id},s=3,v=1\x1b\\")
}

#[cfg(any(not(target_family = "wasm"), test))]
fn stop(id: u32) -> String {
    format!("\x1b_Ga=a,q=2,i={id},s=1\x1b\\")
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(Playing {
    mode,
    browser,
    reduced_motion,
    browser_max_bytes,
    motions,
    known,
    moving,
    still,
    too_large,
    full_anim_requested,
    anim_ids,
    anim_keys,
    next_anim_id,
    browser_anim_ready,
    browser_anim_in_decode,
    browser_anim_no_room,
    browser_anim_unplayable,
    browser_anim_retry,
    started,
    requests,
    browser_requests,
    rest,
    most_bytes,
});

#[cfg(test)]
mod tests;
