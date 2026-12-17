//! The page's one `<audio>` element (1.4): it plays the voice and audio messages the app
//! asks it to (the rules are `audio`'s, tested natively).
//!
//! A sound's decrypted bytes become a `Blob` (of the type its kind has, from a fixed list)
//! whose object URL is the element's source; the bytes are dropped once the `Blob` holds
//! them. Its URL is revoked when it ends, when another sound replaces it, when it is
//! stopped (also at logout and at the app's stop) and at `pagehide`. The element is not
//! in the document: it is one `new Audio()`, kept for the page's life, so that what a
//! browser allows it (an iPhone lets an element play only once a tap or key of the user's
//! started it) holds for every sound. That is why the key or tap that starts a sound has
//! the element play a short silent clip at once (`unlock`), before the bytes are there;
//! a sound that then does not come (given up, failed, or of a kind it cannot play) lets
//! the clip go again (`release`). The clip's own end lets nothing go: the bytes may come
//! later than its tenth of a second, and an iPhone needs the readied element then.
//!
//! The lock screen (Media Session) gets play, pause, seek and stop, the position, and
//! only "Voice message" or "Audio" by "matrix-rat" as what plays. Privacy: nothing of a
//! sound (its size, kind, URL or an error's text) goes to the console; fixed kinds only.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use js_sys::{Array, Function, Object, Reflect, Uint8Array};
use matrix_rat_engine::engine::{
    AudioControl, AudioEnd, AudioFormats, PlaybackSpeed, PlayerUpdate, SEEK_SECONDS,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Blob, BlobPropertyBag, HtmlAudioElement, Url};

use crate::audio::{self, Act, Element, Event, Out};
use crate::dom;
use crate::shell::{Shell, Work};

/// What the lock screen asks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum SessionAct {
    Play,
    Pause,
    /// Back (negative) or forward, by this many seconds.
    SeekBy(f64),
    SeekTo(f64),
    Stop,
}

/// The element and the sound it has.
pub(crate) struct AudioOut {
    element: HtmlAudioElement,
    out: RefCell<Out>,
    /// The object URL of the sound's `Blob`, while the element has it.
    url: RefCell<Option<String>>,
    /// The object URL of the silent clip that readies the element; made when first
    /// needed, revoked at `pagehide` and at the app's stop.
    silent: RefCell<Option<String>>,
    /// Whether the active sound may update `navigator.mediaSession` (`false` for unsent
    /// recorded voice-message previews so recordings stay out of lock-screen metadata).
    media_session: Cell<bool>,
    /// Playback speed applied to the current sound (`1.0`, `1.25`, `1.5`, or `2.0`),
    /// kept so `loadedmetadata` can re-apply it if WebKit/Safari resets `playbackRate`
    /// while loading a new source.
    speed: Cell<f64>,
}

impl AudioOut {
    /// The element (`new Audio()`), or `None` where the browser has none: then the app is
    /// not told it can play anything, and offers "Download original" only.
    pub(crate) fn new() -> Option<Self> {
        let element = HtmlAudioElement::new().ok()?;
        element.set_preload("auto");
        set_preserves_pitch(&element, true);
        dom::register_crash_media_element(element.as_ref());
        Some(Self {
            element,
            out: RefCell::new(Out::default()),
            url: RefCell::new(None),
            silent: RefCell::new(None),
            media_session: Cell::new(true),
            speed: Cell::new(1.0),
        })
    }

    /// The kinds this browser plays (`canPlayType`), for `App::set_audio_formats`.
    pub(crate) fn formats(&self) -> AudioFormats {
        audio::formats(|probe| self.element.can_play_type(probe))
    }

    /// True when a sound that owns Media Session metadata (not an unsent voice-note
    /// preview) is currently loaded in the audio element.
    pub(crate) fn has_media_session(&self) -> bool {
        self.out.borrow().current().is_some() && self.media_session.get()
    }

    /// The element's events and the lock screen's actions go to `shell`.
    pub(crate) fn install(shell: &Rc<Shell>) {
        let Some(out) = shell.audio() else {
            return;
        };
        for (kind, event) in [
            ("loadedmetadata", Event::Loaded),
            ("durationchange", Event::Moved),
            ("playing", Event::Moved),
            ("pause", Event::Moved),
            ("timeupdate", Event::Moved),
            ("seeked", Event::Moved),
            ("ended", Event::Ended),
            ("error", Event::Error),
        ] {
            let weak = Rc::downgrade(shell);
            let closure = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                if let Some(shell) = weak.upgrade() {
                    shell.on_audio_event(event);
                }
            });
            if out
                .element
                .add_event_listener_with_callback(kind, closure.as_ref().unchecked_ref())
                .is_err()
            {
                dom::log_kind("a sound's listener could not be added");
            }
            closure.forget();
        }
    }

    /// What the element says of itself now.
    fn state(&self) -> Element {
        Element {
            current: self.element.current_time(),
            duration: self.element.duration(),
            paused: self.element.paused(),
            ended: self.element.ended(),
            failed: self.element.error().is_some(),
        }
    }

    /// Inside the user's key or tap that starts a sound: the element plays a short
    /// silent clip, so that it may play the sound when its bytes come (`play`). `voice`:
    /// the sound is a voice message (what the lock screen says while it loads).
    pub(crate) fn unlock(&self, voice: bool, video_active: bool) -> Option<PlayerUpdate> {
        // What played before was stopped already; the app hears of nothing more of it.
        let ended = self.out.borrow_mut().end(AudioEnd::Stopped);
        let silent = {
            let mut silent = self.silent.borrow_mut();
            if silent.is_none() {
                *silent = object_url(&silent_wav(), "audio/wav");
            }
            silent.clone()
        };
        let Some(silent) = silent else {
            self.unload(video_active);
            dom::log_kind("the sound could not be readied");
            return ended;
        };
        // The lock screen names nothing even for this moment: only what kind it is.
        self.media_session.set(true);
        set_metadata(Some(voice));
        self.set_source(&silent, None);
        match self.element.play() {
            // Its answer does not matter (the sound's own `play()` follows); awaited so
            // that the browser reports no refusal of it.
            Ok(promise) => wasm_bindgen_futures::spawn_local(async move {
                let _ = JsFuture::from(promise).await;
            }),
            Err(_) => dom::log_kind("the sound could not be readied"),
        }
        ended
    }

    /// The bytes of sound `id` arrived: the element plays them. `mime` is the `Blob`'s
    /// type (empty if the kind is not known), `voice` whether it is a voice message (for
    /// the lock screen), `speed` the initial playback rate (with pitch kept). What the
    /// app is to hear at once, if it failed.
    #[expect(
        clippy::too_many_arguments,
        reason = "internal browser-shell helper matching OsRequest::PlayAudio fields"
    )]
    pub(crate) fn play(
        &self,
        shell: &Rc<Shell>,
        id: u64,
        bytes: Vec<u8>,
        mime: &str,
        voice: bool,
        media_session: bool,
        speed: PlaybackSpeed,
    ) -> Option<PlayerUpdate> {
        let url = object_url(&bytes, mime);
        // The Blob holds them now.
        drop(bytes);
        let generation = self.out.borrow_mut().play(id, voice);
        let Some(url) = url else {
            self.unload(shell.video_active());
            dom::log_kind("a sound could not be played");
            return self.out.borrow_mut().end(AudioEnd::Failed);
        };
        self.media_session.set(media_session);
        if media_session {
            set_metadata(Some(voice));
        } else if !shell.video_active() {
            set_metadata(None);
            set_playback_state("none");
            clear_position();
        }
        self.set_source(&url, Some(url.clone()));
        self.apply_speed(speed.factor());
        self.start(shell, generation)
    }

    /// Sets `defaultPlaybackRate`, `playbackRate`, and `preservesPitch` (plus WebKit's
    /// prefixed fallback for older Safari) on the element.
    fn apply_speed(&self, rate: f64) {
        self.speed.set(rate);
        self.element.set_default_playback_rate(rate);
        self.element.set_playback_rate(rate);
        set_preserves_pitch(&self.element, true);
    }

    /// The element's source becomes `src`; the URL of the sound before is revoked (a
    /// new source ends the old one's load). `own`: the sound's URL, revoked later.
    fn set_source(&self, src: &str, own: Option<String>) {
        self.element.set_src(src);
        let before = std::mem::replace(&mut *self.url.borrow_mut(), own);
        if let Some(before) = before {
            let _ = Url::revoke_object_url(&before);
        }
    }

    /// The element plays (the sound of `generation`): a refusal ends it.
    fn start(&self, shell: &Rc<Shell>, generation: u64) -> Option<PlayerUpdate> {
        let promise = match self.element.play() {
            Ok(promise) => promise,
            Err(_) => {
                self.unload(shell.video_active());
                return self.out.borrow_mut().end(AudioEnd::Failed);
            }
        };
        if self.media_session.get() {
            set_playback_state("playing");
        }
        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            let Err(error) = JsFuture::from(promise).await else {
                return;
            };
            let name = Reflect::get(&error, &JsValue::from_str("name"))
                .ok()
                .and_then(|name| name.as_string())
                .unwrap_or_default();
            if let Some(end) = audio::refused(&name) {
                on_refused(&weak, generation, end);
            }
        });
        None
    }

    /// What the app hears of an event of the element's; a sound that ended is let go.
    pub(crate) fn on_event(&self, event: Event, video_active: bool) -> Vec<PlayerUpdate> {
        if event == Event::Loaded && self.out.borrow().current().is_some() {
            // WebKit/Safari may reset `playbackRate` during initial metadata load after
            // changing `src`; re-apply the chosen rate once metadata is ready.
            self.apply_speed(self.speed.get());
        }
        let element = self.state();
        let updates = self.out.borrow_mut().on_event(event, element);
        if self.out.borrow().current().is_none() {
            if !updates.is_empty() {
                self.unload(video_active);
            }
        } else if self.media_session.get() {
            set_playback_state(if element.paused { "paused" } else { "playing" });
            if let Some((duration, position)) = audio::position_state(element) {
                set_position(duration, position, self.element.playback_rate());
            }
        }
        updates
    }

    /// The app's `control` of sound `id`.
    pub(crate) fn control(
        &self,
        shell: &Rc<Shell>,
        id: u64,
        control: AudioControl,
    ) -> Option<PlayerUpdate> {
        let act = self.out.borrow().control(id, control, self.state())?;
        self.act(shell, act)
    }

    fn act(&self, shell: &Rc<Shell>, act: Act) -> Option<PlayerUpdate> {
        match act {
            Act::Play => {
                let generation = self.out.borrow().generation();
                return self.start(shell, generation);
            }
            Act::Pause => {
                let _ = self.element.pause();
            }
            Act::SeekTo(seconds) => self.element.set_current_time(seconds),
            Act::SetSpeed(rate) => {
                self.apply_speed(rate);
                if self.media_session.get()
                    && let Some((duration, position)) = audio::position_state(self.state())
                {
                    set_position(duration, position, self.element.playback_rate());
                }
            }
            Act::Stop => return self.stop(shell.video_active()),
        }
        None
    }

    /// What the lock screen asked, of the sound the element has.
    pub(crate) fn session(&self, shell: &Rc<Shell>, asked: SessionAct) -> Option<PlayerUpdate> {
        if !self.media_session.get() {
            return None;
        }
        self.out.borrow().current()?;
        let element = self.state();
        let act = match asked {
            SessionAct::Play if element.paused => Act::Play,
            SessionAct::Play => return None,
            SessionAct::Pause => Act::Pause,
            SessionAct::SeekBy(by) => {
                // Whole seconds, as the keys move it.
                let by = by.round().clamp(-3600.0, 3600.0) as i32;
                Act::SeekTo(audio::seek_target(element.current, element.duration, by))
            }
            SessionAct::SeekTo(at) => Act::SeekTo(audio::seek_target(at, element.duration, 0)),
            SessionAct::Stop => Act::Stop,
        };
        self.act(shell, act)
    }

    /// Stops what plays and lets its `Blob` go: logout, `pagehide`, the lock screen's
    /// stop. What the app is to hear (once).
    pub(crate) fn stop(&self, video_active: bool) -> Option<PlayerUpdate> {
        let _ = self.element.pause();
        self.unload(video_active);
        self.out.borrow_mut().end(AudioEnd::Stopped)
    }

    /// The sound the element was readied for will not come (`OsRequest::ReleaseAudio`):
    /// unless it plays one of the app's sounds already, it lets the silent clip go, and
    /// the lock screen names nothing.
    pub(crate) fn release(&self, video_active: bool) {
        if self.out.borrow().may_let_go() {
            self.unload(video_active);
        }
    }

    /// As [`Self::stop`], and the silent clip goes too (`pagehide`, the app's stop).
    pub(crate) fn close(&self, video_active: bool) -> Option<PlayerUpdate> {
        let ended = self.stop(video_active);
        if let Some(silent) = self.silent.borrow_mut().take() {
            let _ = Url::revoke_object_url(&silent);
        }
        ended
    }

    /// The element lets its source go (`removeAttribute("src")` and `load()`: an empty
    /// `src` would be the page's own address), and the sound's URL is revoked.
    fn unload(&self, video_active: bool) {
        let _ = self.element.pause();
        if self.element.has_attribute("src") {
            let _ = self.element.remove_attribute("src");
            self.element.load();
        }
        if let Some(url) = self.url.borrow_mut().take() {
            let _ = Url::revoke_object_url(&url);
        }
        if !video_active {
            set_metadata(None);
            set_playback_state("none");
            clear_position();
        }
    }
}

impl Drop for AudioOut {
    fn drop(&mut self) {
        dom::unregister_crash_media_element(self.element.as_ref());
    }
}

/// Sets `preservesPitch` on `element` (with WebKit/Gecko prefixed fallbacks for older
/// Safari and Firefox builds so sped-up voice stays natural).
fn set_preserves_pitch(element: &HtmlAudioElement, preserve: bool) {
    let target: &JsValue = element.as_ref();
    let flag = JsValue::from_bool(preserve);
    let _ = Reflect::set(target, &JsValue::from_str("preservesPitch"), &flag);
    for prefixed in ["webkitPreservesPitch", "mozPreservesPitch"] {
        let key = JsValue::from_str(prefixed);
        if Reflect::has(target, &key).unwrap_or(false) {
            let _ = Reflect::set(target, &key, &flag);
        }
    }
}

/// `play()` of the sound of `generation` was refused: unless another came meanwhile, the
/// sound ends and the app hears why.
fn on_refused(weak: &Weak<Shell>, generation: u64, end: AudioEnd) {
    let Some(shell) = weak.upgrade() else {
        return;
    };
    let Some(out) = shell.audio() else {
        return;
    };
    if !out.out.borrow().is_current(generation) {
        return;
    }
    dom::log_kind(match end {
        AudioEnd::Refused => "the browser did not let a sound start",
        AudioEnd::Finished | AudioEnd::Failed | AudioEnd::Stopped => "a sound could not be played",
    });
    out.unload(shell.video_active());
    let ended = out.out.borrow_mut().end(end);
    if let Some(update) = ended {
        shell.run(Work::Audio(update));
    }
}

/// Builds a `Blob` directly over `bytes` in wasm linear memory using a short-lived
/// `Uint8Array` view so only the `Blob`'s own copy is allocated (no intermediate JS
/// `ArrayBuffer` copy).
///
/// With `externref`, `wasm-bindgen`'s slot-table slab (`Slab::alloc`) can allocate in
/// linear memory when full and trigger `memory.grow`, detaching `view`'s buffer so
/// `new Blob([view])` silently returns a 0-byte `Blob`. Verifying `blob.size()` catches
/// that case and falls back once to a standalone JS `Uint8Array` copy (which is immune
/// to `memory.grow`). Returns `None` if the browser refuses allocation or the size still
/// does not match.
pub(crate) fn blob_from_bytes(bytes: &[u8], mime: &str) -> Option<Blob> {
    let bag = BlobPropertyBag::new();
    if !mime.is_empty() {
        bag.set_type(mime);
    }
    let expected = bytes.len() as f64;
    // SAFETY: `bytes` is a live shared slice in wasm linear memory; we perform no direct
    // Rust allocation between creating `view` and the synchronous `Blob` constructor, and
    // we drop `parts` and `view` before returning. If `wasm-bindgen`'s externref slab
    // happens to grow linear memory while wrapping `view`/`parts`, the view detaches and
    // produces a shorter (0-byte) Blob, which the `size()` check below rejects before
    // falling back to a detached JS copy.
    let view = unsafe { Uint8Array::view(bytes) };
    let parts = Array::of1(&view);
    if let Ok(blob) = Blob::new_with_u8_array_sequence_and_options(&parts, &bag)
        && blob.size() == expected
    {
        return Some(blob);
    }
    drop(parts);
    drop(view);
    let copy = Uint8Array::from(bytes);
    let fallback_parts = Array::of1(&copy);
    let blob = Blob::new_with_u8_array_sequence_and_options(&fallback_parts, &bag).ok()?;
    (blob.size() == expected).then_some(blob)
}

/// An object URL of a `Blob` of `bytes` of type `mime` (none if empty). Copies directly
/// from wasm linear memory into the `Blob` via [`blob_from_bytes`]; the caller drops its
/// slice/buffer immediately after.
pub(crate) fn object_url(bytes: &[u8], mime: &str) -> Option<String> {
    let blob = blob_from_bytes(bytes, mime)?;
    Url::create_object_url_with_blob(&blob).ok()
}

/// A tenth of a second of silence: 8-bit mono PCM at 8 kHz in a WAV file, which every
/// browser plays.
pub(crate) fn silent_wav() -> Vec<u8> {
    const RATE: u32 = 8_000;
    const SAMPLES: u32 = RATE / 10;
    let mut wav = Vec::with_capacity(44 + SAMPLES as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + SAMPLES).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    // PCM, one channel, the rate, bytes a second, a block of one byte, eight bits.
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&8u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&SAMPLES.to_le_bytes());
    // Eight-bit samples are unsigned: 128 is silence.
    wav.resize(44 + SAMPLES as usize, 0x80);
    wav
}

/// `navigator.mediaSession`, where the browser has it (it is not in web-sys's stable
/// API, so it is reached by name).
fn media_session() -> Option<JsValue> {
    let navigator = dom::window()?.navigator();
    let session = Reflect::get(&navigator, &JsValue::from_str("mediaSession")).ok()?;
    (!session.is_undefined() && !session.is_null()).then_some(session)
}

/// What the lock screen names as playing: a voice message, other audio, or nothing.
fn set_metadata(voice: Option<bool>) {
    set_metadata_title(voice.map(audio::title));
}

/// Sets generic Media Session metadata (`title` by `"matrix-rat"`), or clears it on `None`.
pub(crate) fn set_metadata_title(title: Option<&str>) {
    let Some(session) = media_session() else {
        return;
    };
    let metadata = title
        .and_then(|title| {
            let window: JsValue = dom::window()?.into();
            let constructor = Reflect::get(&window, &JsValue::from_str("MediaMetadata"))
                .ok()?
                .dyn_into::<Function>()
                .ok()?;
            let init = Object::new();
            Reflect::set(&init, &"title".into(), &title.into()).ok()?;
            Reflect::set(&init, &"artist".into(), &audio::ARTIST.into()).ok()?;
            Reflect::construct(&constructor, &Array::of1(&init)).ok()
        })
        .unwrap_or(JsValue::NULL);
    let _ = Reflect::set(&session, &"metadata".into(), &metadata);
}

/// `playing`, `paused` or `none`.
pub(crate) fn set_playback_state(state: &str) {
    if let Some(session) = media_session() {
        let _ = Reflect::set(&session, &"playbackState".into(), &state.into());
    }
}

/// The lock screen's progress, reporting the actual playback rate so the lock-screen
/// scrubber advances at the real speed between position updates.
pub(crate) fn set_position(duration: f64, position: f64, playback_rate: f64) {
    let Some(session) = media_session() else {
        return;
    };
    let Some(set) = Reflect::get(&session, &"setPositionState".into())
        .ok()
        .and_then(|set| set.dyn_into::<Function>().ok())
    else {
        return;
    };
    let rate = if playback_rate.is_finite() && playback_rate > 0.0 {
        playback_rate
    } else {
        1.0
    };
    let state = Object::new();
    let _ = Reflect::set(&state, &"duration".into(), &duration.into());
    let _ = Reflect::set(&state, &"playbackRate".into(), &rate.into());
    let _ = Reflect::set(&state, &"position".into(), &position.into());
    // It throws where the numbers do not fit, which `position_state` prevents.
    let _ = set.call1(&session, &state);
}

/// The lock screen forgets the progress it showed: `setPositionState()` with nothing
/// clears it (where the browser has it; an error is no matter).
pub(crate) fn clear_position() {
    let Some(session) = media_session() else {
        return;
    };
    if let Some(set) = Reflect::get(&session, &"setPositionState".into())
        .ok()
        .and_then(|set| set.dyn_into::<Function>().ok())
    {
        let _ = set.call0(&session);
    }
}

/// A number the lock screen's action gave (`seekOffset`, `seekTime`).
fn number(details: &JsValue, name: &str) -> Option<f64> {
    Reflect::get(details, &JsValue::from_str(name))
        .ok()
        .and_then(|value| value.as_f64())
        .filter(|value| value.is_finite())
}

/// The lock screen's play, pause, seek and stop act on the element; what it then says
/// goes to the app as any of its events does.
pub(crate) fn install_session(shell: &Rc<Shell>) {
    let Some(session) = media_session() else {
        return;
    };
    let Some(set_handler) = Reflect::get(&session, &"setActionHandler".into())
        .ok()
        .and_then(|set| set.dyn_into::<Function>().ok())
    else {
        return;
    };
    type Asked = fn(&JsValue) -> Option<SessionAct>;
    let actions: [(&str, Asked); 6] = [
        ("play", |_| Some(SessionAct::Play)),
        ("pause", |_| Some(SessionAct::Pause)),
        ("seekbackward", |details| {
            let by = number(details, "seekOffset").unwrap_or(f64::from(SEEK_SECONDS));
            Some(SessionAct::SeekBy(-by.abs()))
        }),
        ("seekforward", |details| {
            let by = number(details, "seekOffset").unwrap_or(f64::from(SEEK_SECONDS));
            Some(SessionAct::SeekBy(by.abs()))
        }),
        ("seekto", |details| {
            number(details, "seekTime").map(SessionAct::SeekTo)
        }),
        ("stop", |_| Some(SessionAct::Stop)),
    ];
    for (name, asked) in actions {
        let weak = Rc::downgrade(shell);
        let closure = Closure::<dyn FnMut(JsValue)>::new(move |details: JsValue| {
            let Some(asked) = asked(&details) else {
                return;
            };
            if let Some(shell) = weak.upgrade() {
                shell.on_media_session(asked);
            }
        });
        // A browser that knows no such action throws: it is left out.
        let _ = set_handler.call2(&session, &name.into(), closure.as_ref());
        closure.forget();
    }
}

impl Shell {
    /// An event of the sound's element.
    pub(crate) fn on_audio_event(self: &Rc<Self>, event: Event) {
        if self.stopped() {
            return;
        }
        let Some(out) = self.audio() else {
            return;
        };
        for update in out.on_event(event, self.video_active()) {
            self.run(Work::Audio(update));
        }
    }
}
