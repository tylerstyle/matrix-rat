//! The pictures of rooms and people: asked for as they are drawn, kept within limits of their
//! own, made for the cells of a kitty terminal or handed to the browser as compressed bytes.
//! Where the browser's page puts them is in [`super::placements`].

use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use ratatui::layout::Rect;

use super::encoding::{Encoded, encode_avatar};
use super::placements::{
    AvatarKind, AvatarPlacement, BrowserAvatarGuard, browser_avatar_retry_wait,
};
use super::small::{
    AVATAR_TIMEOUT_RETRIES_MAX, AvatarScaleError, BrowserAvatar, Small, SmallState,
    needs_browser_avatar_reencode,
};
use super::{ImageStore, REQUEST_TIMEOUT};
use crate::app::OsRequest;
use crate::images::{Decoded, Pixels};
use crate::time::Instant;

/// Room pictures kept natively; at 96x96 each that is some 20 MB at the very most. On
/// top of that each keeps, for each size it is drawn at, what the terminal is sent:
/// kitty's base64 of the pixels of those cells, which is a third more than their four
/// bytes each. That is at most [`AVATAR_SIZES`] for each, so 512 x 3 in all; with cells
/// of 10 by 20 pixels, some 2 KB for two cells and 9 KB for four by two, some 6 MB for
/// all 512 at both. It grows with the pixels of a cell.
const AVATAR_ENTRIES: usize = 512;

/// Tighter room/user picture cache cap on the browser, matching the browser `blob:` URL
/// LRU cap (`MAX_CACHED_URLS = 128`) and holding only tiny compressed bytes.
pub(super) const BROWSER_AVATAR_ENTRIES: usize = 128;

/// Total compressed-byte budget for browser avatars held in wasm memory (`avatar_bytes_by_id`),
/// evicted LRU alongside [`BROWSER_AVATAR_ENTRIES`] so bloated or spam avatars cannot grow
/// wasm linear memory unboundedly.
const BROWSER_AVATAR_BYTES: usize = 4 * 1024 * 1024;

/// Sizes a room picture is kept made for at once: it is drawn at two (see
/// [`ImageStore::avatar`]), and one more is spare. Frames that draw it at more sizes
/// keep them all, until two frames in a row draw fewer.
const AVATAR_SIZES: usize = 3;

impl ImageStore {
    pub(super) fn max_avatar_entries(&self) -> usize {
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

    pub(super) fn clear_browser_avatars(&mut self) {
        self.avatar_bytes_by_id.clear();
        self.avatar_bytes_total = 0;
    }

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
}

#[cfg(test)]
mod tests;
