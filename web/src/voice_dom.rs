//! Browser voice message recorder (`navigator.mediaDevices.getUserMedia` +
//! `MediaRecorder` `audio/webm;codecs=opus` + best-effort `AnalyserNode` waveform ->
//! RFC 7845 `audio/ogg` remux).
//!
//! Privacy & lifecycle guarantees:
//! - [`is_supported`] checks feature flags only and **never** calls `getUserMedia`.
//! - Every `MediaStreamTrack` is stopped (clearing the browser's microphone indicator)
//!   and the `AudioContext` is closed on normal stop, discard/cancel, error, size cap,
//!   room change, logout, `pagehide`, `Shell::stop`, and drop — including when a pending
//!   permission prompt resolves after cancellation.
//! - Nothing about the recording is ever sent to Media Session or logged (static kind
//!   strings only through [`dom::log_kind`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use js_sys::{Object, Reflect, Uint8Array};
use matrix_rat_engine::engine::{
    Instant, RecordControl, RecordEvent, RecordFailure, RecordLimitStatus, RecordLimits,
    RecordUpdate, WebmOpusStream, sleep_until,
};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{
    AnalyserNode, AudioContext, AudioContextState, Blob, BlobEvent, MediaRecorder,
    MediaRecorderOptions, MediaStream, MediaStreamConstraints, MediaStreamTrack,
};

use crate::dom;
use crate::shell::{Shell, Work};
use crate::voice::{self, BrowserMeter};

/// Whether this browser supports voice recording (`isSecureContext`,
/// `navigator.mediaDevices.getUserMedia`, and `MediaRecorder` with
/// `audio/webm;codecs=opus`). Never triggers a microphone permission prompt.
pub(crate) fn is_supported() -> bool {
    let Some(window) = dom::window() else {
        return false;
    };
    if !window.is_secure_context() {
        return false;
    }
    let Ok(devices) = window.navigator().media_devices() else {
        return false;
    };
    let has_gum = Reflect::get(&devices, &JsValue::from_str("getUserMedia"))
        .ok()
        .is_some_and(|v| v.is_function());
    if !has_gum {
        return false;
    }
    let has_mr = Reflect::get(&window, &JsValue::from_str("MediaRecorder"))
        .ok()
        .is_some_and(|v| v.is_function());
    if !has_mr {
        return false;
    }
    MediaRecorder::is_type_supported(voice::MIME_TYPE)
}

/// Stops every track on `stream` immediately so no browser microphone indicator lingers.
fn stop_stream_tracks(stream: &MediaStream) {
    dom::unregister_crash_media_stream(stream);
    let tracks = stream.get_tracks();
    for i in 0..tracks.length() {
        if let Ok(track) = tracks.get(i).dyn_into::<MediaStreamTrack>() {
            track.stop();
        }
    }
}

struct ActiveTake {
    id: u64,
    gen_tag: u64,
    limits: RecordLimits,
    stopping: bool,
    full: bool,
    stream: Option<MediaStream>,
    recorder: Option<MediaRecorder>,
    audio_ctx: Option<AudioContext>,
    analyser: Option<AnalyserNode>,
    sample_buf: Vec<u8>,
    meter: BrowserMeter,
    chunks: Vec<Blob>,
    chunk_bytes: usize,
    started_ms: f64,
    last_report_ms: f64,
    _on_data: Option<Closure<dyn FnMut(BlobEvent)>>,
    _on_stop: Option<Closure<dyn FnMut(web_sys::Event)>>,
    _on_error: Option<Closure<dyn FnMut(web_sys::Event)>>,
}

impl ActiveTake {
    fn new(id: u64, gen_tag: u64, limits: RecordLimits) -> Self {
        Self {
            id,
            gen_tag,
            limits,
            stopping: false,
            full: false,
            stream: None,
            recorder: None,
            audio_ctx: None,
            analyser: None,
            sample_buf: Vec::new(),
            meter: BrowserMeter::default(),
            chunks: Vec::new(),
            chunk_bytes: 0,
            started_ms: 0.0,
            last_report_ms: 0.0,
            _on_data: None,
            _on_stop: None,
            _on_error: None,
        }
    }

    fn teardown_media(&mut self) {
        if let Some(recorder) = self.recorder.take() {
            recorder.set_ondataavailable(None);
            recorder.set_onstop(None);
            recorder.set_onerror(None);
            let _ = recorder.stop();
        }
        self._on_data = None;
        self._on_stop = None;
        self._on_error = None;
        self.analyser = None;
        if let Some(ctx) = self.audio_ctx.take() {
            let _ = ctx.close();
        }
        if let Some(stream) = self.stream.take() {
            stop_stream_tracks(&stream);
        }
    }
}

impl Drop for ActiveTake {
    fn drop(&mut self) {
        self.teardown_media();
    }
}

/// Manages at most one active browser voice recording.
#[derive(Default)]
pub(crate) struct VoiceRecorder {
    active: RefCell<Option<ActiveTake>>,
    generation: Cell<u64>,
    /// Recording ID currently awaiting `blob.arrayBuffer()` / remux in [`finalize_take`],
    /// so a concurrent `Stop` or `Cancel` (e.g. spontaneous track end followed by `Alt-M`)
    /// is ignored instead of answering `Cancelled` and dropping the finished take.
    finishing: Cell<Option<u64>>,
}

impl VoiceRecorder {
    /// Starts requesting microphone permission and recording inside the user's tap or key
    /// gesture. Returns an immediate failure update if unsupported.
    pub(crate) fn start(
        &self,
        shell: &Rc<Shell>,
        id: u64,
        limits: RecordLimits,
    ) -> Option<RecordUpdate> {
        // Drop any earlier recording synchronously, stopping its microphone tracks.
        self.cancel();
        if !is_supported() {
            return Some(RecordUpdate {
                id,
                event: RecordEvent::Failed(RecordFailure::Unsupported),
            });
        }
        let Some(window) = dom::window() else {
            return Some(RecordUpdate {
                id,
                event: RecordEvent::Failed(RecordFailure::Unsupported),
            });
        };
        let Ok(devices) = window.navigator().media_devices() else {
            return Some(RecordUpdate {
                id,
                event: RecordEvent::Failed(RecordFailure::Unsupported),
            });
        };
        let constraints = MediaStreamConstraints::new();
        constraints.set_audio(&raw_mic_audio_constraints());
        let promise = match devices.get_user_media_with_constraints(&constraints) {
            Ok(promise) => promise,
            Err(err) => {
                dom::log_kind("microphone recording did not start");
                return Some(RecordUpdate {
                    id,
                    event: RecordEvent::Failed(voice::map_media_error(&error_name(&err))),
                });
            }
        };
        // Best-effort AudioContext created and resumed synchronously inside the user's
        // tap/key gesture (required on Safari/iOS WebKit so it does not stay suspended
        // and feed flat 128s into the waveform meter).
        let audio_ctx = AudioContext::new().ok().inspect(|ctx| {
            let _ = ctx.resume();
        });
        let gen_tag = self.next_gen();
        let mut take = ActiveTake::new(id, gen_tag, limits);
        take.audio_ctx = audio_ctx;
        *self.active.borrow_mut() = Some(take);

        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            let result = JsFuture::from(promise).await;
            let Some(shell) = weak.upgrade() else {
                if let Ok(val) = result
                    && let Ok(stream) = val.dyn_into::<MediaStream>()
                {
                    stop_stream_tracks(&stream);
                }
                return;
            };
            if shell.stopped() {
                if let Ok(val) = result
                    && let Ok(stream) = val.dyn_into::<MediaStream>()
                {
                    stop_stream_tracks(&stream);
                }
                return;
            }
            match result {
                Err(err) => {
                    let failure = voice::map_media_error(&error_name(&err));
                    let still_ours = shell.voice().take_if_gen(gen_tag).is_some();
                    if still_ours {
                        dom::log_kind("microphone recording did not start");
                        shell.run(Work::Recording(RecordUpdate {
                            id,
                            event: RecordEvent::Failed(failure),
                        }));
                    }
                }
                Ok(val) => {
                    let Ok(stream) = val.dyn_into::<MediaStream>() else {
                        if shell.voice().take_if_gen(gen_tag).is_some() {
                            dom::log_kind("microphone recording did not start");
                            shell.run(Work::Recording(RecordUpdate {
                                id,
                                event: RecordEvent::Failed(RecordFailure::Start),
                            }));
                        }
                        return;
                    };
                    dom::register_crash_media_stream(&stream);
                    shell.voice().begin_with_stream(&shell, id, gen_tag, stream);
                }
            }
        });
        None
    }

    /// Handles `Stop` (finish and keep) or `Cancel` (discard immediately) for `id`.
    /// Unknown `id`s (neither active nor finalizing, e.g. already cancelled on `pagehide`
    /// before bfcache restore) are answered with [`RecordEvent::Cancelled`] so the engine
    /// can never stick in `Saving`.
    pub(crate) fn control(&self, shell: &Rc<Shell>, id: u64, control: RecordControl) {
        match control {
            RecordControl::Cancel => {
                let active_state = self
                    .active
                    .borrow()
                    .as_ref()
                    .map(|t| voice::ActiveTakeState {
                        id: t.id,
                        stopping: t.stopping,
                        has_recorder: t.recorder.is_some(),
                    });
                match voice::classify_control(
                    RecordControl::Cancel,
                    active_state,
                    self.finishing.get(),
                    id,
                ) {
                    voice::ControlDecision::CancelActive => self.cancel(),
                    voice::ControlDecision::Ignore => {}
                    voice::ControlDecision::ReplyCancelled
                    | voice::ControlDecision::StopActive
                    | voice::ControlDecision::CancelPendingAndReply => {
                        shell.run(Work::Recording(RecordUpdate {
                            id,
                            event: RecordEvent::Cancelled,
                        }));
                    }
                }
            }
            RecordControl::Stop => self.stop_internal(shell, id, false),
        }
    }

    /// Cancels any active recording immediately, stopping all microphone tracks and
    /// closing `AudioContext` synchronously (`pagehide`, logout, `Shell::stop`, discard).
    pub(crate) fn cancel(&self) {
        let _ = self.next_gen();
        self.finishing.set(None);
        let _dropped = self.active.borrow_mut().take();
    }

    fn next_gen(&self) -> u64 {
        let next = self.generation.get().wrapping_add(1);
        self.generation.set(next);
        next
    }

    fn take_if_gen(&self, gen_tag: u64) -> Option<ActiveTake> {
        let mut slot = self.active.borrow_mut();
        if slot.as_ref().is_some_and(|t| t.gen_tag == gen_tag) {
            slot.take()
        } else {
            None
        }
    }

    fn begin_with_stream(&self, shell: &Rc<Shell>, id: u64, gen_tag: u64, stream: MediaStream) {
        let state = {
            let mut slot = self.active.borrow_mut();
            match slot.as_mut() {
                Some(t) if t.gen_tag == gen_tag => Some((t.limits, t.audio_ctx.take())),
                _ => None,
            }
        };
        let Some((limits, prewarmed_ctx)) = state else {
            // Cancelled, stopped while pending, or replaced while the permission prompt
            // was open.
            stop_stream_tracks(&stream);
            return;
        };

        let Some(recorder) = make_media_recorder(&stream) else {
            if let Some(ctx) = prewarmed_ctx {
                let _ = ctx.close();
            }
            stop_stream_tracks(&stream);
            let _ = self.take_if_gen(gen_tag);
            dom::log_kind("microphone recording is not supported");
            shell.run(Work::Recording(RecordUpdate {
                id,
                event: RecordEvent::Failed(RecordFailure::Unsupported),
            }));
            return;
        };

        // Best-effort AnalyserNode for live level bar and outgoing waveform (never
        // connected to `ctx.destination` so there is zero speaker feedback).
        let (audio_ctx, analyser, sample_buf) = make_analyser(prewarmed_ctx, &stream);

        let on_data = {
            let weak = Rc::downgrade(shell);
            Closure::<dyn FnMut(BlobEvent)>::new(move |ev: BlobEvent| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                let Some(blob) = ev.data() else {
                    return;
                };
                let size = blob.size();
                if !size.is_finite() || size <= 0.0 {
                    return;
                }
                let too_large = {
                    let mut slot = shell.voice().active.borrow_mut();
                    let Some(take) = slot.as_mut().filter(|t| t.gen_tag == gen_tag) else {
                        return;
                    };
                    let add = size as usize;
                    let next = take.chunk_bytes.saturating_add(add);
                    if next > take.limits.bytes {
                        true
                    } else {
                        take.chunk_bytes = next;
                        take.chunks.push(blob);
                        false
                    }
                };
                if too_large {
                    let _ = shell.voice().take_if_gen(gen_tag);
                    dom::log_kind("microphone recording grew too large");
                    shell.run(Work::Recording(RecordUpdate {
                        id,
                        event: RecordEvent::Failed(RecordFailure::TooLarge),
                    }));
                }
            })
        };

        let on_error = {
            let weak = Rc::downgrade(shell);
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                if shell.voice().take_if_gen(gen_tag).is_some() {
                    dom::log_kind("microphone recording failed");
                    shell.run(Work::Recording(RecordUpdate {
                        id,
                        event: RecordEvent::Failed(RecordFailure::Encoder),
                    }));
                }
            })
        };

        let on_stop = {
            let weak = Rc::downgrade(shell);
            Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                let Some(take) = shell.voice().take_if_gen(gen_tag) else {
                    return;
                };
                finalize_take(&shell, id, take, false);
            })
        };

        recorder.set_ondataavailable(Some(on_data.as_ref().unchecked_ref()));
        recorder.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        recorder.set_onstop(Some(on_stop.as_ref().unchecked_ref()));

        if recorder.start_with_time_slice(voice::TIMESLICE_MS).is_err() {
            recorder.set_ondataavailable(None);
            recorder.set_onerror(None);
            recorder.set_onstop(None);
            if let Some(ctx) = audio_ctx {
                let _ = ctx.close();
            }
            stop_stream_tracks(&stream);
            let _ = self.take_if_gen(gen_tag);
            dom::log_kind("microphone recording did not start");
            shell.run(Work::Recording(RecordUpdate {
                id,
                event: RecordEvent::Failed(RecordFailure::Start),
            }));
            return;
        }

        let now = dom::now_ms();
        {
            let mut slot = self.active.borrow_mut();
            let Some(take) = slot.as_mut().filter(|t| t.gen_tag == gen_tag) else {
                // Superseded unexpectedly; clean up immediately.
                recorder.set_ondataavailable(None);
                recorder.set_onerror(None);
                recorder.set_onstop(None);
                let _ = recorder.stop();
                if let Some(ctx) = audio_ctx {
                    let _ = ctx.close();
                }
                stop_stream_tracks(&stream);
                return;
            };
            take.stream = Some(stream);
            take.recorder = Some(recorder);
            take.audio_ctx = audio_ctx;
            take.analyser = analyser;
            take.sample_buf = sample_buf;
            take.started_ms = now;
            take.last_report_ms = now;
            take._on_data = Some(on_data);
            take._on_stop = Some(on_stop);
            take._on_error = Some(on_error);
        }

        shell.run(Work::Recording(RecordUpdate {
            id,
            event: RecordEvent::Started,
        }));

        // Poll microphone level and monotonic clock without holding any RefCell borrow
        // across `.await`.
        let weak = Rc::downgrade(shell);
        wasm_bindgen_futures::spawn_local(async move {
            loop {
                sleep_until(Instant::now() + Duration::from_millis(voice::SAMPLE_STEP_MS)).await;
                let Some(shell) = weak.upgrade() else {
                    return;
                };
                if shell.stopped() {
                    return;
                }
                let now = dom::now_ms();
                let step = {
                    let mut slot = shell.voice().active.borrow_mut();
                    let Some(take) = slot
                        .as_mut()
                        .filter(|t| t.gen_tag == gen_tag && !t.stopping)
                    else {
                        return;
                    };
                    let ctx_running = take
                        .audio_ctx
                        .as_ref()
                        .is_some_and(|ctx| ctx.state() == AudioContextState::Running);
                    if let Some(analyser) = take.analyser.clone() {
                        take.meter.sample_if_running(ctx_running, || {
                            analyser.get_byte_time_domain_data(&mut take.sample_buf);
                            &take.sample_buf
                        });
                    }
                    let secs = ((now - take.started_ms).max(0.0)) / 1000.0;
                    let elapsed = Duration::from_secs_f64(secs);
                    if matches!(
                        voice::check_elapsed(elapsed, limits),
                        RecordLimitStatus::Reached
                    ) {
                        take.full = true;
                        let level = take.meter.take_level();
                        Some((limits.longest, level, true))
                    } else if now - take.last_report_ms >= voice::REPORT_STEP_MS {
                        take.last_report_ms = now;
                        let level = take.meter.take_level();
                        Some((elapsed, level, false))
                    } else {
                        None
                    }
                };
                if let Some((elapsed, level, hit_limit)) = step {
                    shell.run(Work::Recording(RecordUpdate {
                        id,
                        event: RecordEvent::Level { elapsed, level },
                    }));
                    if hit_limit {
                        shell.voice().stop_internal(&shell, id, true);
                        return;
                    }
                }
            }
        });
    }

    fn stop_internal(&self, shell: &Rc<Shell>, id: u64, full: bool) {
        enum Action {
            AlreadyStopping,
            Cancelled,
            StopRecorder {
                recorder: MediaRecorder,
                gen_tag: u64,
            },
        }
        let action = {
            let mut slot = self.active.borrow_mut();
            let active_state = slot.as_ref().map(|t| voice::ActiveTakeState {
                id: t.id,
                stopping: t.stopping,
                has_recorder: t.recorder.is_some(),
            });
            match voice::classify_control(
                RecordControl::Stop,
                active_state,
                self.finishing.get(),
                id,
            ) {
                voice::ControlDecision::Ignore => Action::AlreadyStopping,
                voice::ControlDecision::StopActive => match slot.as_mut() {
                    Some(take) => {
                        take.stopping = true;
                        take.full |= full;
                        match take.recorder.clone() {
                            Some(recorder) => Action::StopRecorder {
                                recorder,
                                gen_tag: take.gen_tag,
                            },
                            None => {
                                *slot = None;
                                Action::Cancelled
                            }
                        }
                    }
                    None => Action::Cancelled,
                },
                voice::ControlDecision::CancelPendingAndReply => {
                    *slot = None;
                    Action::Cancelled
                }
                voice::ControlDecision::ReplyCancelled | voice::ControlDecision::CancelActive => {
                    Action::Cancelled
                }
            }
        };
        match action {
            Action::AlreadyStopping => {}
            Action::Cancelled => {
                shell.run(Work::Recording(RecordUpdate {
                    id,
                    event: RecordEvent::Cancelled,
                }));
            }
            Action::StopRecorder { recorder, gen_tag } => {
                if recorder.stop().is_err() {
                    if let Some(take) = self.take_if_gen(gen_tag) {
                        finalize_take(shell, id, take, true);
                    }
                    return;
                }
                // Failsafe in case a browser drops or suspends `onstop`: release mic
                // tracks cleanly and salvage any collected timeslice chunks instead of
                // throwing the recording away.
                let weak = Rc::downgrade(shell);
                wasm_bindgen_futures::spawn_local(async move {
                    sleep_until(Instant::now() + Duration::from_millis(voice::STOP_FALLBACK_MS))
                        .await;
                    let Some(shell) = weak.upgrade() else {
                        return;
                    };
                    if shell.stopped() {
                        return;
                    }
                    if let Some(take) = shell.voice().take_if_gen(gen_tag) {
                        finalize_take(&shell, id, take, true);
                    }
                });
            }
        }
    }
}

/// Immediately releases microphone tracks / `AudioContext` and streams `take.chunks`
/// chunk-by-chunk into [`WebmOpusStream`] (`A1-6`) so neither JS nor wasm ever holds a
/// full-recording concatenated `Blob`, `ArrayBuffer`, or raw WebM `Vec<u8>` alongside the
/// remuxed Ogg/Opus output. When `from_failsafe` is true and no chunks were captured yet,
/// reports `RecordFailure::Encoder`.
fn finalize_take(shell: &Rc<Shell>, id: u64, mut take: ActiveTake, from_failsafe: bool) {
    take.teardown_media();
    let chunks = std::mem::take(&mut take.chunks);
    let meter = std::mem::take(&mut take.meter);
    let full = take.full;
    let limits = take.limits;
    drop(take);

    if from_failsafe && chunks.is_empty() {
        dom::log_kind("microphone recording did not finish stopping");
        shell.run(Work::Recording(RecordUpdate {
            id,
            event: RecordEvent::Failed(RecordFailure::Encoder),
        }));
        return;
    }

    let chunk_sizes: Vec<f64> = chunks.iter().map(Blob::size).collect();
    let total_hint = match voice::plan_chunk_stream(&chunk_sizes, limits.bytes) {
        Ok(total) => total,
        Err(failure) => {
            drop(chunks);
            dom::log_kind("microphone recording could not be kept");
            shell.run(Work::Recording(RecordUpdate {
                id,
                event: RecordEvent::Failed(failure),
            }));
            return;
        }
    };

    shell.voice().finishing.set(Some(id));
    let weak_inner = Rc::downgrade(shell);
    wasm_bindgen_futures::spawn_local(async move {
        let mut remuxer = WebmOpusStream::new(limits.bytes, limits.bytes, total_hint);
        let mut scratch: Vec<u8> = Vec::new();
        let mut stream_err: Option<RecordFailure> = None;

        for chunk in chunks {
            let buf = JsFuture::from(chunk.array_buffer()).await;
            // Drop each chunk Blob handle as soon as its small ArrayBuffer resolves.
            drop(chunk);
            if weak_inner.upgrade().is_none_or(|s| s.stopped()) {
                return;
            }
            match buf {
                Ok(ab) => {
                    let view = Uint8Array::new(&ab);
                    let len = view.length() as usize;
                    if len > limits.bytes {
                        drop(view);
                        drop(ab);
                        stream_err = Some(RecordFailure::TooLarge);
                        break;
                    }
                    if len > 0
                        && let Err(failure) = voice::push_chunk_sliced(
                            &mut remuxer,
                            &mut scratch,
                            len,
                            |offset, dst| {
                                let end = (offset + dst.len()) as u32;
                                view.subarray(offset as u32, end).copy_to(dst);
                            },
                        )
                    {
                        drop(view);
                        drop(ab);
                        stream_err = Some(failure);
                        break;
                    }
                    // Release JS ArrayBuffer/view immediately after streaming its slices.
                    drop(view);
                    drop(ab);
                }
                Err(_) => {
                    dom::log_kind("microphone recording could not be read");
                    stream_err = Some(RecordFailure::Encoder);
                    break;
                }
            }
        }
        drop(scratch);

        let Some(shell) = weak_inner.upgrade() else {
            return;
        };
        if shell.voice().finishing.get() == Some(id) {
            shell.voice().finishing.set(None);
        }
        if shell.stopped() {
            return;
        }
        let event = match stream_err {
            Some(failure) => {
                dom::log_kind("microphone recording could not be kept");
                RecordEvent::Failed(failure)
            }
            None => match remuxer
                .finish(from_failsafe)
                .map_err(voice::map_remux_error)
                .and_then(|remuxed| voice::finish_remuxed(remuxed, limits, &meter, full))
            {
                Ok(recording) => RecordEvent::Done(recording),
                Err(failure) => {
                    dom::log_kind("microphone recording could not be kept");
                    RecordEvent::Failed(failure)
                }
            },
        };
        shell.run(Work::Recording(RecordUpdate { id, event }));
    });
}

/// Builds a plain `MediaTrackConstraints` dictionary turning off call processing
/// (`echoCancellation`, `noiseSuppression`, `autoGainControl`) as bare `false` booleans
/// (never `{ exact: false }`), so unsupported toggles degrade cleanly instead of throwing
/// `OverconstrainedError`.
fn raw_mic_audio_constraints() -> JsValue {
    let audio = Object::new();
    for key in voice::RAW_MIC_FALSE_CONSTRAINTS {
        let _ = Reflect::set(&audio, &JsValue::from_str(key), &JsValue::FALSE);
    }
    audio.into()
}

fn make_media_recorder(stream: &MediaStream) -> Option<MediaRecorder> {
    let opts = MediaRecorderOptions::new();
    opts.set_mime_type(voice::MIME_TYPE);
    opts.set_audio_bits_per_second(voice::AUDIO_BITS_PER_SECOND);
    if let Ok(rec) = MediaRecorder::new_with_media_stream_and_media_recorder_options(stream, &opts)
    {
        return Some(rec);
    }
    // Retry without bitrate hint in case a browser rejects the numeric option.
    let plain = MediaRecorderOptions::new();
    plain.set_mime_type(voice::MIME_TYPE);
    MediaRecorder::new_with_media_stream_and_media_recorder_options(stream, &plain).ok()
}

fn make_analyser(
    prewarmed: Option<AudioContext>,
    stream: &MediaStream,
) -> (Option<AudioContext>, Option<AnalyserNode>, Vec<u8>) {
    let Some(ctx) = prewarmed.or_else(|| AudioContext::new().ok()) else {
        return (None, None, Vec::new());
    };
    let _ = ctx.resume();
    let Ok(source) = ctx.create_media_stream_source(stream) else {
        let _ = ctx.close();
        return (None, None, Vec::new());
    };
    let Ok(analyser) = ctx.create_analyser() else {
        let _ = ctx.close();
        return (None, None, Vec::new());
    };
    analyser.set_fft_size(voice::ANALYSER_FFT_SIZE);
    if source.connect_with_audio_node(&analyser).is_err() {
        let _ = ctx.close();
        return (None, None, Vec::new());
    }
    let buf = vec![128u8; voice::ANALYSER_FFT_SIZE as usize];
    (Some(ctx), Some(analyser), buf)
}

fn error_name(error: &JsValue) -> String {
    Reflect::get(error, &JsValue::from_str("name"))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}
