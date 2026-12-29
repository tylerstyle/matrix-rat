//! The pictures of rooms and people. Whoever draws one asks for it, and a coloured tile stands
//! there until it has arrived. How they are kept is in [`super::small`]; where the browser's
//! page puts them is in [`super::placements`].

use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use ratatui::layout::Rect;

use super::ImageStore;
use super::encoding::Encoded;
use super::placements::AvatarKind;
#[cfg(test)]
use super::small::SmallState;
use super::small::{Answer, BrowserAvatar, Limits, Rules, Shape};
use crate::images::{Decoded, Pixels};
#[cfg(test)]
use crate::time::Instant;

/// Room pictures kept natively; at 96x96 each that is some 20 MB at the very most. On
/// top of that each keeps, for each size it is drawn at, what the terminal is sent:
/// kitty's base64 of the pixels of those cells, which is a third more than their four
/// bytes each. That is at most three sizes for each, so 512 x 3 in all; with cells
/// of 10 by 20 pixels, some 2 KB for two cells and 9 KB for four by two, some 6 MB for
/// all 512 at both. It grows with the pixels of a cell.
const AVATAR_ENTRIES: usize = 512;

/// Tighter room/user picture cache cap on the browser, matching the browser `blob:` URL
/// LRU cap (`MAX_CACHED_URLS = 128`) and holding only tiny compressed bytes.
pub(super) const BROWSER_AVATAR_ENTRIES: usize = 128;

/// Total compressed-byte budget for browser avatars held in wasm memory, evicted LRU
/// alongside [`BROWSER_AVATAR_ENTRIES`] so bloated or spam avatars cannot grow wasm linear
/// memory unboundedly.
const BROWSER_AVATAR_BYTES: usize = 4 * 1024 * 1024;

pub(super) const RULES: Rules = Rules {
    terminal: Limits {
        entries: AVATAR_ENTRIES,
        bytes: None,
    },
    browser: Limits {
        entries: BROWSER_AVATAR_ENTRIES,
        bytes: Some(BROWSER_AVATAR_BYTES),
    },
    in_flight: None,
    // The coloured tile stays.
    failed_again: false,
    only_valid: false,
    shape: Shape::Cut,
};

impl ImageStore {
    /// Keeps the room pictures within their limits.
    pub(super) fn evict_avatars(&mut self) {
        self.avatars.evict(
            self.frame,
            self.platform.is_browser(),
            &mut self.garbage,
            &mut self.avatar_retries,
        );
    }

    /// Makes sure the picture is there or on its way. True if it was asked for only now.
    fn queue_avatar_if_needed(&mut self, url: &str) -> bool {
        let asked = self.avatars.request([url], self.frame);
        if asked {
            self.evict_avatars();
        }
        asked
    }

    /// The addresses asked for since the last call, for the worker.
    pub fn take_avatar_requests(&mut self) -> Vec<String> {
        self.avatars.take_requests()
    }

    /// Ensures `url` is queued for download (even on non-kitty terminals) and returns its
    /// decoded pixels immediately when already cached.
    pub fn request_avatar(&mut self, url: &str) -> Option<Pixels> {
        if self.queue_avatar_if_needed(url) {
            return None;
        }
        self.avatars.pixels(url).map(Arc::clone)
    }

    /// The picture of a room or a person ready to draw into `cells` (columns and rows),
    /// if there is one yet. Asks for it otherwise. Only with real graphics: two cells of
    /// half blocks are four pixels. `covered` as for [`ImageStore::inline`].
    ///
    /// It is made for each size it is drawn at, and kept for each: the room list draws
    /// it four cells by two with room previews on, everything else two by one, and the
    /// two are on screen together or take turns in a narrow window.
    pub fn avatar(&mut self, url: &str, cells: (u16, u16), covered: bool) -> Option<&mut Encoded> {
        if !self.is_kitty() || self.queue_avatar_if_needed(url) {
            return None;
        }
        if !covered {
            // (It takes no other's place: their number is the only limit in a terminal.)
            self.avatars
                .make(url, cells, self.graphics, &mut self.next_id);
        }
        self.avatars
            .made(url, cells, covered, self.frame, &mut self.garbage)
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
        if self.queue_avatar_if_needed(url) || covered {
            return false;
        }
        self.avatars
            .file_id(url)
            .is_some_and(|id| self.place_small(id, area, skip, total_rows, kind))
    }

    /// The worker fetched (or failed to fetch) a room's picture (native decoded path, or
    /// failure from either platform).
    pub fn on_avatar(&mut self, url: &str, result: Result<Decoded, String>) {
        let browser = self.platform.is_browser();
        // (No room is made for it: their number is the only limit in a terminal.)
        self.avatars.on_fetched(url, result, self.frame, browser);
    }

    /// The worker fetched header-verified compressed avatar bytes on the browser, for native
    /// `<img>` `blob:` URL display.
    pub fn on_avatar_bytes(
        &mut self,
        url: &str,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    ) {
        let answer = self.avatars.on_file(
            url,
            BrowserAvatar { bytes, mime },
            original,
            self.frame,
            &mut self.next_avatar_id,
            &mut self.next_bitmap_id,
        );
        match answer {
            Answer::Kept => self.evict_avatars(),
            Answer::ToScale(job) => self.bitmap_requests.push(job),
            Answer::Failed | Answer::Nothing => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn expire_avatar_retry_for_test(&mut self, url: &str) {
        if let Some(avatar) = self.avatars.items.get_mut(url)
            && let SmallState::RetryLater { retry_at } = &mut avatar.state
        {
            *retry_at = Some(Instant::now() - Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests;
