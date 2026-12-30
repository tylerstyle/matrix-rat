//! Where the browser's page lays real pictures over the cells: what is placed in a frame, the
//! cells kept clear for it, and the pause after the page could not show one. The pictures
//! themselves come from [`super::bitmaps`], [`super::avatars`] and [`super::emotes`].

use std::collections::HashMap;
use std::time::Duration;

use ratatui::buffer::Cell;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};

use super::viewer::ViewerState;
use super::{Entry, ImageStore, State};
use crate::time::Instant;

/// Initial cooldown before retrying a browser `<canvas>` avatar whose DOM creation failed,
/// doubling on consecutive failures up to [`BROWSER_AVATAR_RETRY_MAX`] and resetting on
/// success so persistent failures never blink the tile every second.
const BROWSER_AVATAR_RETRY_FIRST: Duration = Duration::from_secs(1);

const BROWSER_AVATAR_RETRY_MAX: Duration = Duration::from_secs(60);

/// The pause after the `failures`th consecutive browser avatar DOM failure:
/// [`BROWSER_AVATAR_RETRY_FIRST`] (1 s), doubling up to [`BROWSER_AVATAR_RETRY_MAX`] (60 s).
pub(super) fn browser_avatar_retry_wait(failures: u32) -> Duration {
    BROWSER_AVATAR_RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(BROWSER_AVATAR_RETRY_MAX)
}

/// Per-avatar retry state for browser `<canvas>` creation failures.
#[derive(Default, Debug, Clone, Copy)]
pub(super) struct BrowserAvatarRetry {
    pub(super) failures: u32,
    pub(super) retry_at: Option<Instant>,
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

impl ImageStore {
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
        if self.emotes.has_file(id) {
            self.emotes.rev += 1;
        }
    }

    /// Records that the browser successfully synced `<canvas>` / `<img>` placement(s) for
    /// `id`, resetting any retry backoff accumulated from earlier failures.
    pub fn on_browser_avatar_succeeded(&mut self, id: u64) {
        if !self.avatar_retries.is_empty()
            && self.avatar_retries.remove(&id).is_some()
            && self.emotes.has_file(id)
        {
            self.emotes.rev += 1;
        }
    }

    /// Next retry deadline for a failed browser avatar `id`, if it is currently backed off.
    pub fn avatar_retry_at(&self, id: u64) -> Option<Instant> {
        self.avatar_retries
            .get(&id)
            .and_then(|retry| retry.retry_at)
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

    pub(super) fn record_avatar_failure_at(&mut self, id: u64, now: Instant) -> Duration {
        Self::record_retry_failure_at(
            &mut self.avatar_retries,
            &mut self.avatar_placements,
            &mut self.avatar_guards,
            id,
            now,
            |p| p.id,
        )
    }

    pub(super) fn retry_in_cooldown(
        retries: &mut HashMap<u64, BrowserAvatarRetry>,
        id: u64,
    ) -> bool {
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

    pub(super) fn is_in_cooldown(retries: &HashMap<u64, BrowserAvatarRetry>, id: u64) -> bool {
        retries
            .get(&id)
            .and_then(|r| r.retry_at)
            .is_some_and(|at| Instant::now() < at)
    }

    /// Records where the file `id` of a room picture or a custom emoji is shown in the current
    /// browser frame. `false` in the pause after the page could not show it.
    pub(super) fn place_small(
        &mut self,
        id: u64,
        area: Rect,
        skip: u16,
        total_rows: u16,
        kind: AvatarKind,
    ) -> bool {
        let paused = self.avatar_retry_at(id).is_some();
        if Self::retry_in_cooldown(&mut self.avatar_retries, id) {
            return false;
        }
        // The pause ended here, so `ImageStore::tick` will not find it over: the lines that show a
        // custom emoji by its name are laid out again all the same.
        if paused && self.emotes.has_file(id) {
            self.emotes.rev += 1;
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

    pub(super) fn record_picture_failure_at(&mut self, id: u64, now: Instant) -> Duration {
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

    /// Browser avatar placements recorded during the last frame (empty on the terminal).
    pub fn avatar_placements(&self) -> &[AvatarPlacement] {
        &self.avatar_placements
    }
}

#[cfg(test)]
mod tests;
