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

mod focus;
mod listeners;
mod playing;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use focus::FocusStage;
use js_sys::Reflect;
use matrix_rat_engine::engine::{VideoEvent, VideoFormats, VideoOverlay, VideoPhase, VideoUpdate};
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{Blob, EventTarget, HtmlButtonElement, HtmlElement, HtmlVideoElement, Node, Url};

use crate::audio_dom::{self, SessionAct};
use crate::shell::{Shell, Work};
use crate::video::{self, Event, Out};
use crate::{dom, viewport};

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
            dom::reset_page_scroll();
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
            dom::reset_page_scroll();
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
            // handler runs `dom::reset_page_scroll()` and re-pins the viewport outside `draw`.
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
