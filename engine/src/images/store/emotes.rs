//! The pictures of custom emoji. A line shows the emoji's name until its picture is there, and
//! is laid out again then; those on screen are asked for apart from the drawing, a few at a
//! time. How they are kept is in [`super::small`]; where the browser's page puts them is in
//! [`super::placements`].

use ratatui::layout::Rect;

use super::ImageStore;
use super::encoding::Encoded;
use super::placements::AvatarKind;
use super::small::{Answer, BrowserAvatar, Limits, Rules, Shape, SmallState};
use crate::images::{Decoded, EMOTE_IN_FLIGHT};

/// Custom emoji pictures kept natively, and the memory they may take together with what
/// was made of them for the terminal: 128 of the largest (128x128), or all 256 of the
/// usual smaller ones. Those on screen always stay.
const EMOTE_ENTRIES: usize = 256;

const EMOTE_BYTES: usize = 8 * 1024 * 1024;

/// The same in the browser, where they are kept as compressed bytes in wasm memory.
const BROWSER_EMOTE_ENTRIES: usize = 256;

const BROWSER_EMOTE_BYTES: usize = 16 * 1024 * 1024;

pub(super) const RULES: Rules = Rules {
    terminal: Limits {
        entries: EMOTE_ENTRIES,
        bytes: Some(EMOTE_BYTES),
    },
    browser: Limits {
        entries: BROWSER_EMOTE_ENTRIES,
        bytes: Some(BROWSER_EMOTE_BYTES),
    },
    in_flight: Some(EMOTE_IN_FLIGHT),
    // Its name stands in the line until then.
    failed_again: true,
    only_valid: true,
    shape: Shape::Whole,
};

impl ImageStore {
    /// Whether custom emoji are placed as square `<img>` tiles in the browser overlay.
    pub fn browser_emotes(&self) -> bool {
        self.browser_avatars()
    }

    /// Whether custom emoji are drawn as pictures at all: kitty's protocol on native
    /// terminals, or native `<img>` tiles in the browser.
    pub fn emote_pictures(&self) -> bool {
        self.is_kitty() || self.browser_emotes()
    }

    /// Changes when a custom emoji's picture arrives or goes: the lines it is in are
    /// laid out again, with two cells for it or with its name.
    pub fn emote_rev(&self) -> u64 {
        self.emotes.rev
    }

    /// Whether the picture of a custom emoji is there to be drawn. Lines are laid out
    /// with two cells for it then, and with its name until then.
    pub fn emote_ready(&self, url: &str) -> bool {
        match self.emotes.items.get(url).map(|small| &small.state) {
            Some(SmallState::Ready { .. }) => self.is_kitty(),
            Some(SmallState::BrowserReady { .. }) => self.emote_id(url).is_some(),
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
        let id = self.emotes.file_id(url)?;
        let (bytes, mime) = self.emotes.file(id)?;
        Some((id, bytes, mime))
    }

    /// Opaque id of a browser-ready custom emoji (for the native HTML emoji picker to fetch
    /// bytes via `App::avatar_bytes(id)` without exposing `mxc://` URLs to the DOM layer).
    pub(crate) fn emote_id(&self, url: &str) -> Option<u64> {
        if !self.browser_emotes() {
            return None;
        }
        self.emotes
            .file_id(url)
            .filter(|id| !Self::is_in_cooldown(&self.avatar_retries, *id))
    }

    /// Keeps the custom emoji pictures within their limits.
    pub(super) fn evict_emotes(&mut self) {
        self.emotes.evict(
            self.frame,
            self.platform.is_browser(),
            &mut self.garbage,
            &mut self.avatar_retries,
        );
    }

    /// Makes sure the pictures of the custom emoji that are on screen (or in the open
    /// browser emoji picker) are in the cache or on their way. Called on every frame;
    /// only [`EMOTE_IN_FLIGHT`] are fetched at a time, the others are asked for again in
    /// later frames.
    pub fn request_emotes<'a>(&mut self, urls: impl IntoIterator<Item = &'a str>) {
        if self.emote_pictures() && self.emotes.request(urls, self.frame) {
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
        self.emotes.take_requests()
    }

    /// The worker fetched (or failed to fetch) a custom emoji's picture (native decoded
    /// path, or failure from either platform).
    pub fn on_emote(&mut self, url: &str, result: Result<Decoded, String>) {
        let browser = self.platform.is_browser();
        let answer = self.emotes.on_fetched(url, result, self.frame, browser);
        if matches!(answer, Answer::Kept) {
            self.evict_emotes();
        }
    }

    /// The worker fetched header-verified compressed custom emoji bytes on the browser, for
    /// native square `<img>` `blob:` display.
    pub fn on_emote_bytes(
        &mut self,
        url: &str,
        bytes: Vec<u8>,
        mime: &'static str,
        original: (u32, u32),
    ) {
        let answer = self.emotes.on_file(
            url,
            BrowserAvatar { bytes, mime },
            original,
            self.frame,
            &mut self.next_avatar_id,
            &mut self.next_bitmap_id,
        );
        match answer {
            Answer::Kept => self.evict_emotes(),
            Answer::ToScale(job) => self.bitmap_requests.push(job),
            Answer::Failed | Answer::Nothing => {}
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
        self.emotes.used_in(url, self.frame);
        !covered
            && self
                .emotes
                .file_id(url)
                .is_some_and(|id| self.place_small(id, area, skip, total_rows, AvatarKind::Emote))
    }

    /// A custom emoji's picture ready to draw into `cells`, if it is there: two cells in
    /// a line of text, more for one drawn big. `covered` as for [`ImageStore::inline`].
    pub fn emote(&mut self, url: &str, cells: (u16, u16), covered: bool) -> Option<&mut Encoded> {
        if !self.is_kitty() {
            return None;
        }
        self.emotes.used_in(url, self.frame);
        if !covered
            && self
                .emotes
                .make(url, cells, self.graphics, &mut self.next_id)
        {
            // What was made counts too. This emoji stays: it is drawn in this frame.
            self.evict_emotes();
        }
        self.emotes
            .made(url, cells, covered, self.frame, &mut self.garbage)
    }
}

#[cfg(test)]
mod tests;
