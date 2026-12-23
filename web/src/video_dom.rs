//! The page's single `<video>` overlay element (`#video-overlay` / `#video-player`).
//!
//! Kept statically in `index.html` inside `#term-wrap` so:
//! 1. one long-lived `<video>` element preserves iOS Safari's gesture unlock across videos;
//! 2. `document.createElement("video")` stays untouched (only used off-DOM by
//!    `video_poster_dom` when generating upload thumbnails).
//!
//! All text uses `textContent` and all dynamic layout uses CSSOM `style.setProperty` (no
//! inline `style=` attributes, no new CSP sources). Media Session exposes only `"Video"`
//! by `"matrix-rat"`. Nothing of a video's name, ID, URL, bytes, or raw error text is
//! logged.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use js_sys::Reflect;
use matrix_rat_engine::engine::{VideoEvent, VideoFormats, VideoOverlay, VideoPhase, VideoUpdate};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, EventTarget, HtmlButtonElement, HtmlElement, HtmlVideoElement, Node, Url};

use crate::audio_dom::{
    self, SessionAct, blob_from_bytes, clear_position, object_url, set_metadata_title,
    set_playback_state, set_position, silent_wav,
};
use crate::shell::{Shell, Work};
use crate::video::{self, Element, Event, Out};
use crate::{audio, dom, files_dom, viewport};

#[derive(Clone, Copy, PartialEq, Eq)]
enum FocusStage {
    Loading,
    Player,
    Failed { can_download: bool },
}

/// Handle to the static `#video-overlay` subtree and its one `<video>` element.
pub(crate) struct VideoOut {
    overlay: HtmlElement,
    player: HtmlVideoElement,
    title: HtmlElement,
    message: HtmlElement,
    notice: HtmlElement,
    close_btn: HtmlButtonElement,
    download_btn: HtmlButtonElement,
    out: RefCell<Out>,
    /// Active video's `blob:` URL, revoked on replace, failure, close, logout, or `pagehide`.
    url: RefCell<Option<String>>,
    /// Handle to the active video's `Blob` so `"Download original"` while playing saves
    /// straight from the loaded bytes without copying or re-fetching. Dropped on unload.
    blob: RefCell<Option<Blob>>,
    /// Silent WAV clip's `blob:` URL used for synchronous iOS gesture unlock; revoked only
    /// at `pagehide` and `Shell::stop`.
    silent: RefCell<Option<String>>,
    /// Currently open engine overlay ID (including `Failed` cards where `<video>` is idle).
    shown_id: Cell<Option<u64>>,
    /// Last applied `--mr-video-bottom` CSS pixel value (rounded to 0.1 px).
    last_bottom_tenths: Cell<i32>,
    /// True while a pointer press started directly on the `#video-overlay` backdrop, so a
    /// drag that began inside `#video-card` and ended on the backdrop cannot close the video.
    backdrop_down: Cell<bool>,
    /// True while `#video-overlay` or a descendant holds DOM fullscreen.
    in_fullscreen: Cell<bool>,
    /// Last observed visual-viewport pin (outer `None` before a `visualViewport` was seen).
    last_pin: Cell<Option<Option<viewport::ViewportPin>>>,
    /// Last focus stage applied while the overlay was interactive.
    focus_stage: Cell<Option<FocusStage>>,
    /// Whether the overlay was topmost/interactive on the previous `sync`.
    was_interactive: Cell<bool>,
    /// Element focused before the overlay opened, restored on close (without popping the
    /// soft keyboard on coarse-pointer devices).
    prev_focus: RefCell<Option<HtmlElement>>,
    /// Whether the most recent plain `Tab` key inside the overlay held `Shift`, used by
    /// the `focusin` catcher to wrap escaped focus to the last visible control.
    last_shift_tab: Cell<bool>,
    /// Whether `reclaim_focus` is currently calling `.focus()` (guards against nested
    /// `focusin` loops if the browser redirects focus outside the overlay again).
    reclaiming_focus: Cell<bool>,
    /// Cached DOM text for title and `role="status"` live regions so unchanged frames do
    /// not rewrite `textContent` or re-trigger screen-reader announcements.
    last_title: RefCell<Option<String>>,
    last_message: RefCell<Option<Option<String>>>,
    last_notice: RefCell<Option<Option<String>>>,
}

impl VideoOut {
    /// Looks up the static overlay nodes in `index.html`. Returns `None` if absent.
    pub(crate) fn new() -> Option<Self> {
        let document = dom::document()?;
        let el = |id: &str| document.get_element_by_id(id);
        let overlay = el("video-overlay")?.dyn_into::<HtmlElement>().ok()?;
        let player = el("video-player")?.dyn_into::<HtmlVideoElement>().ok()?;
        let title = el("video-title")?.dyn_into::<HtmlElement>().ok()?;
        let message = el("video-message")?.dyn_into::<HtmlElement>().ok()?;
        let notice = el("video-notice")?.dyn_into::<HtmlElement>().ok()?;
        let close_btn = el("video-close")?.dyn_into::<HtmlButtonElement>().ok()?;
        let download_btn = el("video-download")?.dyn_into::<HtmlButtonElement>().ok()?;
        player.set_preload("auto");
        player.set_controls(true);
        let _ = player.set_attribute("playsinline", "");
        let _ = player.set_attribute("webkit-playsinline", "");
        Some(Self {
            overlay,
            player,
            title,
            message,
            notice,
            close_btn,
            download_btn,
            out: RefCell::new(Out::default()),
            url: RefCell::new(None),
            blob: RefCell::new(None),
            silent: RefCell::new(None),
            shown_id: Cell::new(None),
            last_bottom_tenths: Cell::new(-1),
            backdrop_down: Cell::new(false),
            in_fullscreen: Cell::new(false),
            last_pin: Cell::new(current_viewport_pin()),
            focus_stage: Cell::new(None),
            was_interactive: Cell::new(false),
            prev_focus: RefCell::new(None),
            last_shift_tab: Cell::new(false),
            reclaiming_focus: Cell::new(false),
            last_title: RefCell::new(None),
            last_message: RefCell::new(None),
            last_notice: RefCell::new(None),
        })
    }

    /// Probes container/codec support once via `video.canPlayType`.
    pub(crate) fn formats(&self) -> VideoFormats {
        video::formats(|probe| self.player.can_play_type(probe))
    }

    /// Wires media events, overlay buttons, backdrop tap, and fullscreen exit cleanup.
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(out) = shell.video() else {
            return;
        };
        for (kind, event) in [
            ("loadeddata", Event::LoadedData),
            ("playing", Event::Playing),
            ("pause", Event::Pause),
            ("timeupdate", Event::TimeUpdate),
            ("ended", Event::Ended),
            ("error", Event::Error),
        ] {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_video_event(event);
                }
            });
            if out
                .player
                .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
                .is_err()
            {
                dom::log_kind("a video listener could not be added");
            }
            closure.forget();
        }

        // Close button inside overlay header.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                ev.prevent_default();
                if let Some(shell) = weak.upgrade() {
                    shell.on_video_close_click();
                }
            });
            let _ = out
                .close_btn
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // "Download original" button inside overlay footer.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                ev.prevent_default();
                if let Some(shell) = weak.upgrade() {
                    shell.run(Work::VideoDownload);
                }
            });
            let _ = out
                .download_btn
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // Tap/click on the dimmed backdrop outside `#video-card` closes the overlay only
        // when both `pointerdown` and `click` targeted `#video-overlay` directly (so a drag
        // starting inside `#video-card` and released on the backdrop never closes the clip).
        {
            let weak = Rc::downgrade(shell);
            let overlay_node: JsValue = out.overlay.clone().into();
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                let on_backdrop = ev
                    .target()
                    .is_some_and(|target| JsValue::from(target) == overlay_node);
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.backdrop_down.set(on_backdrop);
                }
            });
            let _ = out
                .overlay
                .add_event_listener_with_callback("pointerdown", closure.as_ref().unchecked_ref());
            closure.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.backdrop_down.set(false);
                }
            });
            let _ = out.overlay.add_event_listener_with_callback(
                "pointercancel",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
        {
            let weak = Rc::downgrade(shell);
            let overlay_node: JsValue = out.overlay.clone().into();
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    let pressed_on_backdrop = video.backdrop_down.replace(false);
                    if pressed_on_backdrop
                        && ev
                            .target()
                            .is_some_and(|target| JsValue::from(target) == overlay_node)
                    {
                        shell.on_video_close_click();
                    }
                }
            });
            let _ = out
                .overlay
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // Keep `last_pin` aligned with ordinary window resizes so closing a video never
        // mistakes an already-handled resize for a viewport change.
        if let Some(window) = dom::window() {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.last_pin.set(current_viewport_pin());
                }
            });
            let _ =
                window.add_event_listener_with_callback("resize", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // iOS Safari native fullscreen video exit and standard Fullscreen API exit:
        // restore window scroll (0, 0) and visual-viewport pin (outside `draw`), firing
        // `resize` only when the visual viewport's size actually changed.
        {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                reset_scroll_only();
                if let Some(shell) = weak.upgrade()
                    && let Some(video) = shell.video()
                {
                    video.sync_viewport_if_changed(true);
                }
            });
            let _ = out.player.add_event_listener_with_callback(
                "webkitendfullscreen",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
        if let Some(document) = dom::document() {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                let Some(video) = shell.video() else {
                    return;
                };
                if let Some(fs) = document_fullscreen_element() {
                    if video.overlay.contains(Some(&fs)) {
                        video.in_fullscreen.set(true);
                    }
                } else if video.in_fullscreen.replace(false) {
                    reset_scroll_only();
                    video.sync_viewport_if_changed(true);
                }
            });
            let _ = document.add_event_listener_with_callback(
                "fullscreenchange",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();

            // Keep native Tab traversal (so `<video controls>` buttons remain reachable
            // and fullscreen never traps focus), pulling focus back only when `focusin`
            // lands outside the topmost modal overlay while not in fullscreen. Uses `Fn`
            // (not `FnMut`) because `reclaim_focus()` calls `.focus()`, which dispatches
            // a nested synchronous `focusin` on `document`.
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn Fn(web_sys::Event)>::new(move |event: web_sys::Event| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped()
                    || !shell.video_interactive()
                    || document_fullscreen_element().is_some()
                {
                    return;
                }
                let Some(video) = shell.video() else {
                    return;
                };
                let inside = event
                    .target()
                    .and_then(|target| target.dyn_into::<Node>().ok())
                    .is_some_and(|node| video.overlay.contains(Some(&node)));
                if !inside {
                    video.reclaim_focus();
                }
            });
            let _ = document
                .add_event_listener_with_callback("focusin", closure.as_ref().unchecked_ref());
            closure.forget();
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.out.borrow().is_active()
    }

    pub(crate) fn shown_id(&self) -> Option<u64> {
        self.shown_id.get()
    }

    /// True when `target` is one of the overlay's interactive controls (`#video-player`,
    /// `#video-close`, or `#video-download`), as opposed to the bare `#video-overlay`
    /// container or a label.
    pub(crate) fn is_control_target(&self, target: &EventTarget) -> bool {
        target.dyn_ref::<Node>().is_some_and(|node| {
            self.player.contains(Some(node))
                || self.close_btn.contains(Some(node))
                || self.download_btn.contains(Some(node))
        })
    }

    /// Records the direction of a native `Tab` / `Shift+Tab` press so `reclaim_focus`
    /// picks the right boundary control if browser traversal leaves `#video-overlay`.
    pub(crate) fn note_tab_direction(&self, shift: bool) {
        self.last_shift_tab.set(shift);
    }

    /// Pulls escaped focus back into `#video-overlay`'s first (or last, after
    /// `Shift+Tab`) visible interactive control.
    fn reclaim_focus(&self) {
        if self.reclaiming_focus.replace(true) {
            return;
        }
        let mut nodes: Vec<&HtmlElement> = Vec::with_capacity(3);
        if !self.close_btn.hidden() {
            nodes.push(self.close_btn.unchecked_ref());
        }
        if !self.player.class_list().contains("mr-video-hidden") {
            nodes.push(self.player.unchecked_ref());
        }
        if !self.download_btn.hidden() {
            nodes.push(self.download_btn.unchecked_ref());
        }
        let shift = self.last_shift_tab.replace(false);
        if let Some(index) = video::reclaim_focus_index(nodes.len(), shift) {
            let _ = nodes[index].focus();
        }
        self.reclaiming_focus.set(false);
    }

    fn set_title(&self, text: &str) {
        let mut last = self.last_title.borrow_mut();
        if last.as_deref() != Some(text) {
            self.title.set_text_content(Some(text));
            *last = Some(text.to_owned());
        }
    }

    fn set_message(&self, text: Option<&str>) {
        let mut last = self.last_message.borrow_mut();
        if last.as_ref().map(|v| v.as_deref()) != Some(text) {
            match text {
                Some(value) => {
                    self.message.set_text_content(Some(value));
                    self.message.set_hidden(false);
                }
                None => {
                    self.message.set_text_content(Some(""));
                    self.message.set_hidden(true);
                }
            }
            *last = Some(text.map(str::to_owned));
        }
    }

    fn set_notice(&self, text: Option<&str>) {
        let mut last = self.last_notice.borrow_mut();
        if last.as_ref().map(|v| v.as_deref()) != Some(text) {
            match text {
                Some(value) => {
                    self.notice.set_text_content(Some(value));
                    self.notice.set_hidden(false);
                }
                None => {
                    self.notice.set_text_content(Some(""));
                    self.notice.set_hidden(true);
                }
            }
            *last = Some(text.map(str::to_owned));
        }
    }

    fn capture_prev_focus(&self) {
        let mut slot = self.prev_focus.borrow_mut();
        if slot.is_some() {
            return;
        }
        let Some(active) = dom::document().and_then(|doc| doc.active_element()) else {
            return;
        };
        if self.overlay.contains(Some(active.as_ref())) {
            return;
        }
        if let Ok(html) = active.dyn_into::<HtmlElement>() {
            *slot = Some(html);
        }
    }

    fn blur_if_focused_inside(&self) {
        if let Some(active) = dom::document().and_then(|doc| doc.active_element())
            && self.overlay.contains(Some(active.as_ref()))
            && let Ok(html) = active.dyn_into::<HtmlElement>()
        {
            let _ = html.blur();
        }
    }

    fn restore_prev_focus(&self) {
        let prev = self.prev_focus.borrow_mut().take();
        self.blur_if_focused_inside();
        let Some(el) = prev else {
            return;
        };
        if !el.is_connected() || el.hidden() {
            return;
        }
        // Never pop the soft keyboard on phones/tablets just because a video closed.
        if dom::coarse_pointer()
            && matches!(
                el.id().as_str(),
                "field-text" | "field-line" | "field-secret"
            )
        {
            return;
        }
        let _ = el.focus();
    }

    fn focus_for_stage(&self, stage: FocusStage) {
        match stage {
            FocusStage::Loading
            | FocusStage::Failed {
                can_download: false,
            } => {
                let _ = self.close_btn.focus();
            }
            FocusStage::Player => {
                let _ = self.player.focus();
            }
            FocusStage::Failed { can_download: true } => {
                let _ = self.download_btn.focus();
            }
        }
    }

    fn sync_viewport_if_changed(&self, force_repin: bool) {
        let Some(next) = current_viewport_pin() else {
            return;
        };
        let before = self.last_pin.replace(Some(next));
        let changed = before.is_some_and(|prev| viewport::size_changed(prev, next));
        if force_repin || before != Some(next) {
            dom::apply_viewport_pin(next);
        }
        if changed {
            dom::dispatch_resize();
        }
    }

    fn state(&self) -> Element {
        Element {
            ready_state: self.player.ready_state(),
            video_width: self.player.video_width(),
            video_height: self.player.video_height(),
            current: self.player.current_time(),
            duration: self.player.duration(),
            paused: self.player.paused(),
            ended: self.player.ended(),
            failed: self.player.error().is_some(),
        }
    }

    /// Synchronously unlocks `#video-player` inside the user's tap or key gesture using a
    /// tiny silent WAV clip (never `video/*` MIME so upload poster tracking stays clean).
    /// Unhides `#video-overlay` immediately (keeping `#video-player` rendered at `1x1`
    /// opacity 0 via `.mr-video-hidden`) so WebKit does not reject `play()` on a
    /// `display: none` element before the next animation frame draws.
    pub(crate) fn unlock(&self) {
        self.capture_prev_focus();
        self.backdrop_down.set(false);
        self.last_shift_tab.set(false);
        self.out.borrow_mut().unlock();
        let _ = self.player.class_list().add_1("mr-video-hidden");
        let _ = self.overlay.class_list().remove_3(
            "mr-video-covered",
            "mr-video-failed",
            "mr-video-tap",
        );
        let _ = self.overlay.set_attribute("aria-modal", "true");
        let _ = self.overlay.remove_attribute("aria-hidden");
        let _ = self.overlay.remove_attribute("inert");
        self.set_title("");
        self.set_message(Some("Loading video…"));
        self.set_notice(None);
        self.download_btn.set_hidden(true);
        self.overlay.set_hidden(false);
        let _ = self.overlay.set_attribute("aria-busy", "true");
        let silent = {
            let mut silent = self.silent.borrow_mut();
            if silent.is_none() {
                *silent = object_url(&silent_wav(), "audio/wav");
            }
            silent.clone()
        };
        let Some(silent) = silent else {
            self.unload(false);
            dom::log_kind("the video could not be readied");
            return;
        };
        self.player.set_loop(false);
        self.player.set_muted(false);
        set_metadata_title(Some(video::TITLE));
        self.set_source(&silent, None, None);
        match self.player.play() {
            Ok(promise) => wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            }),
            Err(_) => dom::log_kind("the video could not be readied"),
        }
    }

    /// Loads decrypted `bytes` into `#video-player` using a static `mime` (`""` lets the
    /// browser probe) and attempts playback. Drops `bytes` as soon as the `Blob` holds them.
    pub(crate) fn play(
        &self,
        shell: &Rc<Shell>,
        id: u64,
        bytes: Vec<u8>,
        mime: &str,
        gif_loop: bool,
    ) -> Option<VideoUpdate> {
        let blob = blob_from_bytes(&bytes, mime);
        drop(bytes);
        let loaded = blob.and_then(|blob| {
            Url::create_object_url_with_blob(&blob)
                .ok()
                .map(|url| (url, blob))
        });
        let generation = self.out.borrow_mut().play(id);
        let Some((url, blob)) = loaded else {
            self.unload(shell.audio_active());
            self.out.borrow_mut().clear();
            dom::log_kind("a video could not be played");
            return Some(VideoUpdate {
                id,
                event: VideoEvent::Unsupported,
            });
        };
        let (loop_on, muted) = video::loop_and_mute(gif_loop);
        self.player.set_loop(loop_on);
        self.player.set_muted(muted);
        set_metadata_title(Some(video::TITLE));
        self.set_source(&url, Some(url.clone()), Some(blob));
        self.start(shell, generation)
    }

    /// Saves the currently loaded video straight from its existing `Blob` (zero byte copy,
    /// zero extra network request).
    pub(crate) fn download_active(&self, name: &str) {
        let blob = self.blob.borrow().clone();
        let Some(blob) = blob else {
            dom::log_kind("a download could not be started");
            return;
        };
        files_dom::download_blob(name, &blob);
    }

    fn set_source(&self, src: &str, own: Option<String>, blob: Option<Blob>) {
        self.player.set_src(src);
        let before = std::mem::replace(&mut *self.url.borrow_mut(), own);
        *self.blob.borrow_mut() = blob;
        if let Some(before) = before {
            let _ = Url::revoke_object_url(&before);
        }
    }

    fn start(&self, shell: &Rc<Shell>, generation: u64) -> Option<VideoUpdate> {
        let promise = match self.player.play() {
            Ok(promise) => promise,
            Err(_) => {
                self.unload(shell.audio_active());
                let id = self.out.borrow().current()?;
                self.out.borrow_mut().clear();
                return Some(VideoUpdate {
                    id,
                    event: VideoEvent::Unsupported,
                });
            }
        };
        set_playback_state("playing");
        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            let Err(error) = JsFuture::from(promise).await else {
                return;
            };
            let name = Reflect::get(&error, &JsValue::from_str("name"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            on_refused(&weak, generation, &name);
        });
        None
    }

    pub(crate) fn on_event(&self, event: Event, audio_active: bool) -> Option<VideoUpdate> {
        let element = self.state();
        let reaction = self.out.borrow_mut().on_event(event, element);
        if reaction.unload {
            dom::log_kind("a video could not be played");
            self.unload(audio_active);
        } else if self.out.borrow().is_active() {
            set_playback_state(video::playback_state(element));
            if let Some((duration, position)) = video::position_state(element) {
                set_position(duration, position, self.player.playback_rate());
            }
        }
        reaction.update
    }

    /// Handles Media Session lock-screen actions when video is the active medium.
    pub(crate) fn session(&self, shell: &Rc<Shell>, asked: SessionAct) -> Option<VideoUpdate> {
        let id = self.out.borrow().current()?;
        let element = self.state();
        match asked {
            SessionAct::Play if element.paused => {
                let generation = self.out.borrow().generation();
                self.start(shell, generation)
            }
            SessionAct::Play => None,
            SessionAct::Pause => {
                let _ = self.player.pause();
                None
            }
            SessionAct::SeekBy(by) => {
                let by = by.round().clamp(-3600.0, 3600.0) as i32;
                let target = audio::seek_target(element.current, element.duration, by);
                self.player.set_current_time(target);
                None
            }
            SessionAct::SeekTo(at) => {
                let target = audio::seek_target(at, element.duration, 0);
                self.player.set_current_time(target);
                None
            }
            SessionAct::Stop => {
                self.close(false, shell.audio_active());
                Some(VideoUpdate {
                    id,
                    event: VideoEvent::Closed,
                })
            }
        }
    }

    /// Pauses playback when the page becomes hidden (`visibilitychange`), keeping the
    /// overlay open at its current playback position.
    pub(crate) fn pause(&self) {
        if self.out.borrow().is_active() {
            let _ = self.player.pause();
            set_playback_state("paused");
        }
    }

    /// True when the video element currently holds a loaded/unlocked video that owns
    /// Media Session metadata (used by `AudioOut::unload` so stopping an earlier sound
    /// never wipes the active video's lock-screen metadata).
    pub(crate) fn has_media_session(&self) -> bool {
        self.out.borrow().is_active() || self.player.has_attribute("src")
    }

    /// Releases the silent unlock clip if the requested video failed or was cancelled
    /// before `PlayVideo`.
    pub(crate) fn release(&self, audio_active: bool) {
        if self.out.borrow().may_let_go() {
            self.unload(audio_active);
        }
    }

    /// Stops playback, exits fullscreen if active, clears `src`, revokes the video `blob:`
    /// URL (and the silent WAV URL when `drop_silent` is true), and resets scroll (re-pinning
    /// and dispatching `resize` only outside `draw`, after fullscreen exit or a genuine size
    /// change).
    pub(crate) fn close(&self, drop_silent: bool, audio_active: bool) {
        let was_active = self.out.borrow().is_active() || self.player.has_attribute("src");
        self.out.borrow_mut().clear();
        let exited_fullscreen = exit_fullscreen_if_inside(&self.overlay, &self.player);
        if exited_fullscreen {
            self.in_fullscreen.set(false);
        }
        self.unload(audio_active);
        if drop_silent && let Some(silent) = self.silent.borrow_mut().take() {
            let _ = Url::revoke_object_url(&silent);
        }
        if was_active {
            reset_scroll_only();
            self.sync_viewport_if_changed(exited_fullscreen);
        }
    }

    /// Mirrors the engine's [`VideoOverlay`] snapshot into the static DOM nodes.
    ///
    /// Runs inside `Shell::draw` after `terminal.draw`, so it must never dispatch `window`
    /// `resize` (which synchronously clears ratzilla's `#term` grid).
    pub(crate) fn sync(&self, overlay: Option<&VideoOverlay>, interactive: bool, bottom_px: f64) {
        let Some(state) = overlay else {
            let was_open = self.shown_id.replace(None).is_some() || !self.overlay.hidden();
            if !was_open {
                return;
            }
            self.backdrop_down.set(false);
            self.last_shift_tab.set(false);
            self.focus_stage.set(None);
            self.was_interactive.set(false);
            self.overlay.set_hidden(true);
            let _ = self.overlay.class_list().remove_3(
                "mr-video-covered",
                "mr-video-failed",
                "mr-video-tap",
            );
            let _ = self.player.class_list().add_1("mr-video-hidden");
            let _ = self.overlay.remove_attribute("aria-busy");
            let _ = self.overlay.set_attribute("aria-modal", "true");
            let _ = self.overlay.remove_attribute("aria-hidden");
            let _ = self.overlay.remove_attribute("inert");
            self.restore_prev_focus();
            reset_scroll_only();
            return;
        };

        let newly_opened = self.shown_id.replace(Some(state.id)).is_none();
        if newly_opened {
            self.capture_prev_focus();
        }
        self.set_title(&state.title);
        self.set_message(state.message.as_deref());
        self.set_notice(state.notice.as_deref());
        self.download_btn.set_hidden(!state.can_download);

        let classes = self.overlay.class_list();
        let _ = classes.toggle_with_force("mr-video-covered", !interactive);
        let _ = classes.toggle_with_force("mr-video-failed", state.phase == VideoPhase::Failed);
        let _ = classes.toggle_with_force("mr-video-tap", state.phase == VideoPhase::TapToPlay);

        let hide_player = matches!(state.phase, VideoPhase::Loading | VideoPhase::Failed);
        let _ = self
            .player
            .class_list()
            .toggle_with_force("mr-video-hidden", hide_player);
        if state.phase == VideoPhase::Loading {
            let _ = self.overlay.set_attribute("aria-busy", "true");
        } else {
            let _ = self.overlay.remove_attribute("aria-busy");
        }

        if interactive {
            let _ = self.overlay.set_attribute("aria-modal", "true");
            let _ = self.overlay.remove_attribute("aria-hidden");
            let _ = self.overlay.remove_attribute("inert");
        } else {
            let _ = self.overlay.set_attribute("aria-modal", "false");
            let _ = self.overlay.set_attribute("aria-hidden", "true");
            let _ = self.overlay.set_attribute("inert", "");
            // Leave `in_fullscreen` set until `fullscreenchange` fires so its
            // handler runs `reset_scroll_only()` and re-pins the viewport outside `draw`.
            let _ = exit_fullscreen_if_inside(&self.overlay, &self.player);
            self.blur_if_focused_inside();
        }

        let bottom = if bottom_px.is_finite() && bottom_px > 0.0 {
            bottom_px
        } else {
            0.0
        };
        let tenths = (bottom * 10.0).round() as i32;
        if self.last_bottom_tenths.replace(tenths) != tenths {
            let _ = self.overlay.style().set_property(
                "--mr-video-bottom",
                &format!("{:.1}px", f64::from(tenths) / 10.0),
            );
        }

        self.overlay.set_hidden(false);

        let stage = match state.phase {
            VideoPhase::Loading => FocusStage::Loading,
            VideoPhase::Playing | VideoPhase::TapToPlay => FocusStage::Player,
            VideoPhase::Failed => FocusStage::Failed {
                can_download: state.can_download,
            },
        };
        let prev_stage = self.focus_stage.replace(Some(stage));
        let prev_interactive = self.was_interactive.replace(interactive);
        if interactive && (newly_opened || !prev_interactive || prev_stage != Some(stage)) {
            self.focus_for_stage(stage);
        }
    }

    fn unload(&self, audio_active: bool) {
        let _ = self.player.pause();
        self.player.set_loop(false);
        self.player.set_muted(false);
        let _ = self.player.class_list().add_1("mr-video-hidden");
        if self.player.has_attribute("src") {
            let _ = self.player.remove_attribute("src");
            self.player.load();
        }
        self.blob.borrow_mut().take();
        if let Some(url) = self.url.borrow_mut().take() {
            let _ = Url::revoke_object_url(&url);
        }
        if !audio_active {
            set_metadata_title(None);
            set_playback_state("none");
            clear_position();
        }
    }
}

fn on_refused(weak: &Weak<Shell>, generation: u64, error_name: &str) {
    let Some(shell) = weak.upgrade() else {
        return;
    };
    let Some(out) = shell.video() else {
        return;
    };
    let reaction = out.out.borrow_mut().on_refused(generation, error_name);
    if reaction.unload {
        dom::log_kind("a video could not be played");
        out.unload(shell.audio_active());
    } else if matches!(
        reaction.update,
        Some(VideoUpdate {
            event: VideoEvent::Refused,
            ..
        })
    ) {
        dom::log_kind("the browser did not let a video start");
        set_playback_state("paused");
    }
    if let Some(update) = reaction.update {
        shell.run(Work::Video(update));
    }
}

/// Whether any element is currently in DOM fullscreen (`document.fullscreenElement` or
/// `webkitFullscreenElement`).
pub(crate) fn document_fullscreen_element() -> Option<web_sys::Element> {
    let document = dom::document()?;
    if let Some(el) = document.fullscreen_element() {
        return Some(el);
    }
    Reflect::get(&document, &JsValue::from_str("webkitFullscreenElement"))
        .ok()
        .and_then(|v| v.dyn_into::<web_sys::Element>().ok())
}

fn exit_fullscreen_if_inside(overlay: &HtmlElement, player: &HtmlVideoElement) -> bool {
    let mut exited = false;
    if let Some(fs) = document_fullscreen_element()
        && overlay.contains(Some(&fs))
        && let Some(document) = dom::document()
    {
        document.exit_fullscreen();
        exited = true;
    }
    if let Ok(exit) = Reflect::get(player, &JsValue::from_str("webkitExitFullscreen"))
        && let Ok(func) = exit.dyn_into::<js_sys::Function>()
        && Reflect::get(player, &JsValue::from_str("webkitDisplayingFullscreen"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        let _ = func.call0(player);
        exited = true;
    }
    exited
}

fn current_viewport_pin() -> Option<Option<viewport::ViewportPin>> {
    let vv = dom::window()?.visual_viewport()?;
    Some(viewport::viewport_pin(dom::visual_viewport_metrics(&vv)))
}

/// Resets window scroll to `(0, 0)` only when actually scrolled, without firing `resize`.
fn reset_scroll_only() {
    let Some(window) = dom::window() else {
        return;
    };
    let sx = window.scroll_x().unwrap_or(0.0);
    let sy = window.scroll_y().unwrap_or(0.0);
    if sx != 0.0 || sy != 0.0 {
        window.scroll_to_with_x_and_y(0.0, 0.0);
    }
}

impl Shell {
    pub(crate) fn on_video_event(self: &Rc<Self>, event: Event) {
        if self.stopped() {
            return;
        }
        let Some(out) = self.video() else {
            return;
        };
        if let Some(update) = out.on_event(event, self.audio_active()) {
            self.run(Work::Video(update));
        }
    }

    pub(crate) fn on_video_close_click(self: &Rc<Self>) {
        if self.stopped() {
            return;
        }
        let Some(id) = self.video().and_then(VideoOut::shown_id) else {
            return;
        };
        self.run(Work::Video(VideoUpdate {
            id,
            event: VideoEvent::Closed,
        }));
    }

    pub(crate) fn on_media_session(self: &Rc<Self>, asked: SessionAct) {
        if self.stopped() {
            return;
        }
        if let Some(video) = self.video()
            && video.is_active()
        {
            if let Some(update) = video.session(self, asked) {
                self.run(Work::Video(update));
            }
            return;
        }
        if let Some(audio) = self.audio()
            && let Some(update) = audio.session(self, asked)
        {
            self.run(Work::Audio(update));
        }
    }

    pub(crate) fn install_media_session(self: &Rc<Self>) {
        audio_dom::install_session(self);
    }
}
