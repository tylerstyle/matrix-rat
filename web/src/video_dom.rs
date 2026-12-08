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
use web_sys::{EventTarget, HtmlButtonElement, HtmlElement, HtmlVideoElement, Node, Url};

use crate::audio_dom::{
    self, SessionAct, clear_position, object_url, set_metadata_title, set_playback_state,
    set_position, silent_wav,
};
use crate::shell::{Shell, Work};
use crate::video::{self, Element, Event, Out};
use crate::{audio, dom, viewport};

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
    /// Silent WAV clip's `blob:` URL used for synchronous iOS gesture unlock; revoked only
    /// at `pagehide` and `Shell::stop`.
    silent: RefCell<Option<String>>,
    /// Currently open engine overlay ID (including `Failed` cards where `<video>` is idle).
    shown_id: Cell<Option<u64>>,
    /// Last applied `--mr-video-bottom` CSS pixel value (rounded to 0.1 px).
    last_bottom_tenths: Cell<i32>,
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
            silent: RefCell::new(None),
            shown_id: Cell::new(None),
            last_bottom_tenths: Cell::new(-1),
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

        // Tap/click on the dimmed backdrop outside `#video-card` closes the overlay.
        {
            let weak = Rc::downgrade(shell);
            let overlay_node: JsValue = out.overlay.clone().into();
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |ev: web_sys::Event| {
                if let Some(target) = ev.target()
                    && JsValue::from(target) == overlay_node
                    && let Some(shell) = weak.upgrade()
                {
                    shell.on_video_close_click();
                }
            });
            let _ = out
                .overlay
                .add_event_listener_with_callback("click", closure.as_ref().unchecked_ref());
            closure.forget();
        }

        // iOS Safari native fullscreen video exit and standard Fullscreen API exit:
        // restore window scroll (0, 0) and visual-viewport pin so the page is never left
        // scrolled or offset.
        {
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                reset_scroll_and_viewport();
            });
            let _ = out.player.add_event_listener_with_callback(
                "webkitendfullscreen",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
        if let Some(document) = dom::document() {
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if document_fullscreen_element().is_none() {
                    reset_scroll_and_viewport();
                }
            });
            let _ = document.add_event_listener_with_callback(
                "fullscreenchange",
                closure.as_ref().unchecked_ref(),
            );
            closure.forget();
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.out.borrow().is_active()
    }

    pub(crate) fn shown_id(&self) -> Option<u64> {
        self.shown_id.get()
    }

    pub(crate) fn contains_target(&self, target: &EventTarget) -> bool {
        target
            .dyn_ref::<Node>()
            .is_some_and(|node| self.overlay.contains(Some(node)))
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
        self.out.borrow_mut().unlock();
        let _ = self.player.class_list().add_1("mr-video-hidden");
        let _ = self.overlay.class_list().remove_3(
            "mr-video-covered",
            "mr-video-failed",
            "mr-video-tap",
        );
        self.title.set_text_content(Some(""));
        self.message.set_text_content(Some("Loading video…"));
        self.message.set_hidden(false);
        self.notice.set_text_content(Some(""));
        self.notice.set_hidden(true);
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
        set_metadata_title(Some(video::TITLE));
        self.set_source(&silent, None);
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
    ) -> Option<VideoUpdate> {
        let url = object_url(&bytes, mime);
        drop(bytes);
        let generation = self.out.borrow_mut().play(id);
        let Some(url) = url else {
            self.unload(shell.audio_active());
            self.out.borrow_mut().clear();
            dom::log_kind("a video could not be played");
            return Some(VideoUpdate {
                id,
                event: VideoEvent::Unsupported,
            });
        };
        set_metadata_title(Some(video::TITLE));
        self.set_source(&url, Some(url.clone()));
        self.start(shell, generation)
    }

    fn set_source(&self, src: &str, own: Option<String>) {
        self.player.set_src(src);
        let before = std::mem::replace(&mut *self.url.borrow_mut(), own);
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
                set_position(duration, position);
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

    /// Releases the silent unlock clip if the requested video failed or was cancelled
    /// before `PlayVideo`.
    pub(crate) fn release(&self, audio_active: bool) {
        if self.out.borrow().may_let_go() {
            self.unload(audio_active);
        }
    }

    /// Stops playback, exits fullscreen if active, clears `src`, revokes the video `blob:`
    /// URL (and the silent WAV URL when `drop_silent` is true), and resets scroll/viewport.
    pub(crate) fn close(&self, drop_silent: bool, audio_active: bool) {
        let was_active = self.out.borrow().is_active() || self.player.has_attribute("src");
        self.out.borrow_mut().clear();
        exit_fullscreen_if_inside(&self.overlay, &self.player);
        self.unload(audio_active);
        if drop_silent && let Some(silent) = self.silent.borrow_mut().take() {
            let _ = Url::revoke_object_url(&silent);
        }
        if was_active {
            reset_scroll_and_viewport();
        }
    }

    /// Mirrors the engine's [`VideoOverlay`] snapshot into the static DOM nodes.
    pub(crate) fn sync(&self, overlay: Option<&VideoOverlay>, interactive: bool, bottom_px: f64) {
        let Some(state) = overlay else {
            let was_open = self.shown_id.replace(None).is_some() || !self.overlay.hidden();
            self.overlay.set_hidden(true);
            let _ = self.overlay.class_list().remove_3(
                "mr-video-covered",
                "mr-video-failed",
                "mr-video-tap",
            );
            let _ = self.player.class_list().add_1("mr-video-hidden");
            let _ = self.overlay.remove_attribute("aria-busy");
            if was_open {
                reset_scroll_and_viewport();
            }
            return;
        };

        let newly_opened = self.shown_id.replace(Some(state.id)).is_none();
        self.title.set_text_content(Some(&state.title));
        match &state.message {
            Some(text) => {
                self.message.set_text_content(Some(text));
                self.message.set_hidden(false);
            }
            None => {
                self.message.set_text_content(Some(""));
                self.message.set_hidden(true);
            }
        }
        match &state.notice {
            Some(text) => {
                self.notice.set_text_content(Some(text));
                self.notice.set_hidden(false);
            }
            None => {
                self.notice.set_text_content(Some(""));
                self.notice.set_hidden(true);
            }
        }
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
        if newly_opened && interactive {
            let _ = self.overlay.focus();
        }
    }

    fn unload(&self, audio_active: bool) {
        let _ = self.player.pause();
        let _ = self.player.class_list().add_1("mr-video-hidden");
        if self.player.has_attribute("src") {
            let _ = self.player.remove_attribute("src");
            self.player.load();
        }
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

fn exit_fullscreen_if_inside(overlay: &HtmlElement, player: &HtmlVideoElement) {
    if let Some(fs) = document_fullscreen_element()
        && overlay.contains(Some(&fs))
        && let Some(document) = dom::document()
    {
        document.exit_fullscreen();
    }
    if let Ok(exit) = Reflect::get(player, &JsValue::from_str("webkitExitFullscreen"))
        && let Ok(func) = exit.dyn_into::<js_sys::Function>()
        && Reflect::get(player, &JsValue::from_str("webkitDisplayingFullscreen"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        let _ = func.call0(player);
    }
}

/// Resets window scroll to `(0, 0)` and re-applies the visual-viewport pin so closing a
/// video or exiting iOS native fullscreen video never leaves the page scrolled or shifted.
pub(crate) fn reset_scroll_and_viewport() {
    let Some(window) = dom::window() else {
        return;
    };
    window.scroll_to_with_x_and_y(0.0, 0.0);
    if let Some(vv) = window.visual_viewport() {
        let pin = viewport::viewport_pin(dom::visual_viewport_metrics(&vv));
        dom::apply_viewport_pin(pin);
        dom::dispatch_resize();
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
