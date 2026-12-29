//! Playing a video: its file, starting it (which the browser may refuse without a tap), pausing it,
//! and what the system shows of it on a locked screen. What the player's events mean is in
//! `crate::video`.

use std::rc::{Rc, Weak};

use js_sys::Reflect;
use matrix_rat_engine::engine::{Content, VideoEvent, VideoUpdate};
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, Url};

use super::VideoOut;
use crate::audio_dom::{
    SessionAct, clear_position, object_url, set_metadata_title, set_playback_state, set_position,
    silent_wav,
};
use crate::shell::{Shell, Work};
use crate::video::{self, Element, Event};
use crate::{audio, dom, files_dom};

impl VideoOut {
    pub(super) fn state(&self) -> Element {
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
        self.overlay.capture_prev_focus();
        self.overlay.forget_press();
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

    /// Loads a decrypted video into `#video-player` using a static `mime` (`""` lets the
    /// browser probe) and attempts playback. Drops `content` as soon as the player's `Blob`
    /// has it.
    pub(crate) fn play(
        &self,
        shell: &Rc<Shell>,
        id: u64,
        content: Content,
        mime: &str,
        gif_loop: bool,
    ) -> Option<VideoUpdate> {
        let blob = files_dom::blob_of(content, mime);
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

    pub(super) fn set_source(&self, src: &str, own: Option<String>, blob: Option<Blob>) {
        self.player.set_src(src);
        let before = std::mem::replace(&mut *self.url.borrow_mut(), own);
        *self.blob.borrow_mut() = blob;
        if let Some(before) = before {
            let _ = Url::revoke_object_url(&before);
        }
    }

    pub(super) fn start(&self, shell: &Rc<Shell>, generation: u64) -> Option<VideoUpdate> {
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

    pub(super) fn unload(&self, audio_active: bool) {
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
