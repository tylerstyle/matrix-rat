//! The pictures of custom emoji: a few are fetched at a time, a failed one is tried again after
//! a while, and a line shows the emoji's name until its picture is there. They have limits of
//! their own, apart from room pictures ([`super::avatars`]) and the pictures of messages.

use ratatui::layout::Rect;

use super::encoding::{Encoded, encode_emote};
use super::placements::{
    AvatarKind, AvatarPlacement, BrowserAvatarGuard, browser_avatar_retry_wait,
};
use super::small::{
    AVATAR_TIMEOUT_RETRIES_MAX, AvatarScaleError, BrowserAvatar, Small, SmallState,
    needs_browser_avatar_reencode,
};
use super::{ImageStore, REQUEST_TIMEOUT};
use crate::app::OsRequest;
use crate::images::{Decoded, EMOTE_IN_FLIGHT};
use crate::time::Instant;

/// Custom emoji pictures kept natively, and the memory they may take together with what
/// was made of them for the terminal: 128 of the largest (128x128), or all 256 of the
/// usual smaller ones. Those on screen always stay.
const EMOTE_ENTRIES: usize = 256;

const EMOTE_BYTES: usize = 8 * 1024 * 1024;

/// Compressed-byte budget for browser custom emoji held in wasm memory (`emote_bytes_by_id`).
const BROWSER_EMOTE_ENTRIES: usize = 256;

const BROWSER_EMOTE_BYTES: usize = 16 * 1024 * 1024;

impl ImageStore {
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

    pub(super) fn clear_browser_emotes(&mut self) {
        self.emote_bytes_by_id.clear();
        self.emote_bytes_total = 0;
    }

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

    pub(super) fn finish_browser_emote_scale(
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
}

#[cfg(test)]
mod tests;
