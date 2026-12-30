//! The pictures that the browser's page lays over the grid itself: avatars, pictures in messages,
//! animations, big emoji and the open viewer. The page asks here what goes where, and says what
//! it could not show. The terminal gets its pictures with the text, from `ui/image.rs`; which
//! ones are fetched is in `media.rs`.

use anyhow::Result;

use super::App;

impl App {
    /// Avatar pictures placed over cells during the last [`draw`](crate::ui::draw) frame
    /// (browser graphics mode only; always empty on the terminal).
    pub fn avatar_placements(&self) -> &[crate::images::AvatarPlacement] {
        self.images.avatar_placements()
    }

    /// Whether a cached browser avatar `id` is still held in the store (not evicted or cleared).
    pub fn has_avatar(&self, id: u64) -> bool {
        self.images.has_avatar(id)
    }

    /// Compressed image bytes and verified MIME type for an active browser avatar `id`
    /// from [`Self::avatar_placements`], or `None` if evicted or unknown. Zero-copy: the
    /// browser's `<img>` layer creates a `Blob` URL directly without PNG re-encoding.
    pub fn avatar_bytes(&self, id: u64) -> Option<(&[u8], &'static str)> {
        self.images.avatar_bytes(id)
    }

    /// Outcome of [`OsRequest::DownscaleAvatar`](super::OsRequest::DownscaleAvatar) from the
    /// browser shell.
    pub fn on_browser_avatar_scaled(
        &mut self,
        id: u64,
        result: Result<(Vec<u8>, &'static str), crate::images::AvatarScaleError>,
    ) {
        if self.images.on_browser_avatar_scaled(id, result) {
            self.dirty = true;
        }
    }

    /// The browser shell failed to create or load an avatar image for `id`: drop it from
    /// active placements, keep the initial tile visible with exponential backoff
    /// (1 s -> 60 s), and redraw.
    pub fn on_browser_avatar_failed(&mut self, id: u64) {
        self.images.on_browser_avatar_failed(id);
        self.dirty = true;
    }

    /// The browser shell successfully synced avatar placement(s) for `id`, resetting
    /// any retry backoff from earlier failures.
    pub fn on_browser_avatar_succeeded(&mut self, id: u64) {
        self.images.on_browser_avatar_succeeded(id);
    }

    /// Next retry deadline for a failed browser avatar `id`, if it is currently backed off.
    pub fn avatar_retry_at(&self, id: u64) -> Option<crate::time::Instant> {
        self.images.avatar_retry_at(id)
    }

    /// Whether `id` still corresponds to an active, non-evicted, non-superseded
    /// [`OsRequest::DownscaleAvatar`](super::OsRequest::DownscaleAvatar) job (`images N1`).
    pub fn has_pending_avatar_rescale(&self, id: u64) -> bool {
        self.images.has_pending_avatar_rescale(id)
    }

    /// Updates measured browser cell size, device pixel ratio, and viewport CSS pixel
    /// dimensions for aspect-ratio picture layout and dynamic decode targets.
    pub fn set_browser_metrics(
        &mut self,
        cell_w: f32,
        cell_h: f32,
        dpr: f64,
        viewport_px: (f64, f64),
    ) {
        let rev_before = self.images.layout_rev;
        self.images
            .set_browser_metrics(cell_w, cell_h, dpr, viewport_px);
        if self.images.layout_rev != rev_before {
            self.dirty = true;
        }
    }

    /// Tells the app that its shell plays the pictures it is told to
    /// ([`plays`](crate::images::PicturePlacement::plays) of a placement). Until then they
    /// stand still in the browser, and nothing says that they could move.
    pub fn set_picture_animations(&mut self, on: bool) {
        self.images.set_browser_animations(on);
        self.dirty = true;
    }

    /// Mirrors `prefers-reduced-motion: reduce`: treats `Auto` like `On click` (still
    /// with `" GIF "` badge until clicked/opened). `Off` stays `Off`.
    pub fn set_reduced_motion(&mut self, reduced: bool) {
        self.images.set_reduced_motion(reduced);
        self.dirty = true;
    }

    /// Sets the browser's compressed-byte cap per animated picture (`10 MiB` desktop,
    /// `4 MiB` touch/coarse).
    pub fn set_browser_animation_limit(&mut self, max_bytes: u64) {
        self.images.set_browser_animation_limit(max_bytes);
        self.dirty = true;
    }

    /// The browser shell stored the compressed animation `Blob` for `anim_id`.
    pub fn on_browser_anim_stored(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_stored(anim_id) {
            self.dirty = true;
        }
    }

    /// The browser shell evicted compressed animation `Blob`s for `anim_ids`.
    pub fn on_browser_anim_evicted(&mut self, anim_ids: &[u64]) {
        if self.images.on_browser_anim_evicted(anim_ids) {
            self.dirty = true;
        }
    }

    /// The browser shell refused storing `anim_id` because pinned visible GIFs fill the cache.
    pub fn on_browser_anim_no_room(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_no_room(anim_id) {
            self.dirty = true;
        }
    }

    /// The browser shell's animated `<img>` fired `error` for `anim_id`: mark unplayable.
    pub fn on_browser_anim_failed(&mut self, anim_id: u64) {
        if self.images.on_browser_anim_failed(anim_id) {
            self.dirty = true;
        }
    }

    /// Real `<canvas>` message and viewer pictures placed over cells during the last
    /// [`draw`](crate::ui::draw) frame (browser only; always empty on the terminal).
    pub fn picture_placements(&self) -> &[crate::images::PicturePlacement] {
        self.images.picture_placements()
    }

    /// Non-overlapping grid cell rectangles dimmed by the browser's single-layer backdrop
    /// overlay (`#backdrop`) on the last [`draw`](crate::ui::draw) frame (browser only;
    /// always empty on the terminal or when no dimming overlay is open).
    pub fn backdrop_dim(&self) -> &[crate::ui::BackdropRect] {
        &self.backdrop_dim
    }

    /// Whether animated pictures may move in the browser, as of the last frame: not while
    /// the screen behind a popup is dimmed. The viewer's own picture stays bright while the
    /// viewer dims what is below it (on a phone the message field under the key bar), and
    /// nothing else is shown beside it then.
    pub fn pictures_may_move(&self) -> bool {
        self.backdrop_dim.is_empty()
            || self.picture_placements().iter().any(|picture| {
                matches!(picture.kind, crate::images::PictureKind::Viewer)
                    && !self.backdrop_dim.iter().any(|dim| {
                        dim.overlaps(picture.x, picture.y, picture.width, picture.height)
                    })
            })
    }

    /// The big emoji the browser's page draws over the grid, as of the last frame (empty
    /// in the terminal).
    pub fn jumbo_placements(&self) -> &[crate::ui::JumboPlacement] {
        self.jumbo.placements()
    }

    /// Strictly disjoint grid cell rectangles cut out of `#avatars` around non-dimming
    /// browser overlays on the last [`draw`](crate::ui::draw) frame (browser only; always
    /// empty on the terminal or when a dimming overlay hides the background).
    pub fn overlay_cutouts(&self) -> &[crate::ui::BackdropRect] {
        &self.overlay_cutouts
    }

    /// Decoded `ImageBitmap` dimensions `(width, height)` for an active browser picture
    /// `id` from [`Self::picture_placements`], or `None` if evicted or unknown.
    pub fn picture_bitmap_size(&self, id: u64) -> Option<(u32, u32)> {
        self.images.picture_bitmap_size(id)
    }

    /// The browser shell failed to create or paint a `<canvas>` for picture `id`: drop
    /// it from active placements, enter exponential backoff (1 s -> 60 s) so half-blocks
    /// fall back on demand, and redraw.
    pub fn report_picture_canvas_failed(&mut self, id: u64) {
        self.images.on_browser_picture_failed(id);
        self.dirty = true;
    }

    /// The browser shell successfully synced `<canvas>` placement(s) for picture `id`,
    /// resetting any retry backoff from earlier failures.
    pub fn report_picture_canvas_ok(&mut self, id: u64) {
        self.images.on_browser_picture_succeeded(id);
    }

    /// Whether the full-window picture viewer is currently open (even if temporarily covered
    /// by Help or a popup such as the Command Palette).
    pub fn viewer_open(&self) -> bool {
        self.images.viewer_open()
    }

    /// Monotonic generation of the currently open viewer entry, or `None` when closed.
    pub fn viewer_generation(&self) -> Option<u64> {
        self.images.viewer_generation()
    }

    /// Whether the full-window picture viewer is open and topmost (not covered by Help or a
    /// modal popup), so touch pinch/pan gestures belong to the viewer.
    pub fn viewer_interactive(&self) -> bool {
        self.images.viewer_open() && self.modal.is_none() && !self.help_open
    }
}
