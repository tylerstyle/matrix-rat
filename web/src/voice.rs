//! Pure rules for opt-in browser voice recording (`MediaRecorder` `audio/webm;codecs=opus`
//! -> RFC 7845 `audio/ogg` remux), tested natively.

use std::time::Duration;

use matrix_rat_engine::engine::{
    BROWSER_STOP_FALLBACK_MS, BROWSER_WARN_BEFORE, RecordControl, RecordFailure, RecordLimitStatus,
    RecordLimits, Recording, RemuxError, Remuxed, build_voice_waveform, is_ogg_opus,
    record_limit_status, remux_webm_opus, remux_webm_opus_salvage, scale_voice_level,
};

/// Container/codec requested from `MediaRecorder` (supported by Chromium, Firefox, and
/// Safari/iOS WebKit since 18.4).
pub const MIME_TYPE: &str = "audio/webm;codecs=opus";

/// Target voice bitrate (`64 kbps` ~= 480 KB/min, ~4.8 MB for a full 10-minute message;
/// well within the 16 MiB cap).
pub const AUDIO_BITS_PER_SECOND: u32 = 64_000;

/// Browser call-processing audio constraints turned off for voice messages so the mic
/// captures raw audio instead of narrowband voice-call mode (on iOS WebKit, leaving
/// `echoCancellation` on puts the mic in call-processing mode). Passed as plain `false`
/// booleans, never `{ exact: false }`, so a device that cannot toggle one does not fail
/// with `OverconstrainedError`.
pub const RAW_MIC_FALSE_CONSTRAINTS: [&str; 3] =
    ["echoCancellation", "noiseSuppression", "autoGainControl"];

/// Chunk interval passed to `MediaRecorder.start(timeslice)` so oversized recordings are
/// aborted during capture instead of after stopping.
pub const TIMESLICE_MS: i32 = 1_000;

/// `AnalyserNode.fftSize` for time-domain peak reads (`4096` samples ~= 85.3 ms at 48 kHz
/// and 92.9 ms at 44.1 kHz). Paired with [`SAMPLE_STEP_MS`] = 80 ms, consecutive reads
/// slightly overlap so peaks across the entire recording are captured without gaps.
pub const ANALYSER_FFT_SIZE: u32 = 4_096;

/// Interval between `AnalyserNode` time-domain waveform samples (12.5 Hz -> 7,500 samples
/// for a full 10-minute recording; overlaps [`ANALYSER_FFT_SIZE`] so no audio is skipped).
pub const SAMPLE_STEP_MS: u64 = 80;

/// Interval between `RecordEvent::Level` updates pushed to the engine.
pub const REPORT_STEP_MS: f64 = 250.0;

/// Failsafe timeout after calling `MediaRecorder.stop()` in case `onstop` never fires.
pub const STOP_FALLBACK_MS: u64 = BROWSER_STOP_FALLBACK_MS;

/// Hard cap on stored waveform peak windows (~20 min at 12.5 Hz).
const MAX_WINDOWS: usize = 15_000;

/// Maps a browser `DOMException.name` from `getUserMedia` / `MediaRecorder` to a static
/// [`RecordFailure`] (raw browser error text is never surfaced or logged).
pub fn map_media_error(name: &str) -> RecordFailure {
    match name {
        "NotAllowedError" | "PermissionDeniedError" | "SecurityError" => {
            RecordFailure::PermissionDenied
        }
        "NotFoundError" | "DevicesNotFoundError" => RecordFailure::NoMicrophone,
        "NotReadableError" | "TrackStartError" | "AbortError" => RecordFailure::MicBusy,
        "NotSupportedError" | "TypeError" => RecordFailure::Unsupported,
        _ => RecordFailure::Start,
    }
}

/// Maps a [`RemuxError`] from [`remux_webm_opus`] to a static [`RecordFailure`].
pub fn map_remux_error(err: RemuxError) -> RecordFailure {
    match err {
        RemuxError::TooLarge => RecordFailure::TooLarge,
        RemuxError::NotOpus => RecordFailure::NotOpus,
        RemuxError::Empty => RecordFailure::TooShort,
        RemuxError::Malformed | RemuxError::InvalidPacket => RecordFailure::Encoder,
    }
}

/// Computes the peak amplitude in `0..=i16::MAX` from `AnalyserNode.getByteTimeDomainData`
/// samples (`0..=255`, silence centered at `128`).
pub fn peak_from_time_domain(samples: &[u8]) -> u16 {
    let max_diff = samples.iter().map(|&b| b.abs_diff(128)).max().unwrap_or(0);
    ((u32::from(max_diff) * u32::from(i16::MAX as u16)) / 128) as u16
}

/// Collects live microphone peak windows for the composer level bar and outgoing MSC3246
/// waveform (`0..=1024`, thinned to at most 100 bars).
#[derive(Default)]
pub struct BrowserMeter {
    windows: Vec<u16>,
    current: u16,
    loudest: u16,
    observed: bool,
}

impl BrowserMeter {
    pub fn push_peak(&mut self, peak: u16) {
        let clamped = peak.min(i16::MAX as u16);
        self.observed = true;
        self.current = self.current.max(clamped);
        self.loudest = self.loudest.max(clamped);
        if self.windows.len() < MAX_WINDOWS {
            self.windows.push(clamped);
        }
    }

    /// Samples one `AnalyserNode` time-domain buffer only when the `AudioContext` is
    /// actually `Running`. Suspended or interrupted contexts (e.g. Safari/iOS WebKit)
    /// return flat `128` silence; skipping `read` avoids both wasted copies and false
    /// `"Only silence was recorded"` warnings.
    pub fn sample_if_running<'a>(&mut self, ctx_running: bool, read: impl FnOnce() -> &'a [u8]) {
        if ctx_running {
            let peak = peak_from_time_domain(read());
            self.push_peak(peak);
        }
    }

    /// Loudest moment since the last call, scaled to `0..=MAX_AMPLITUDE`.
    pub fn take_level(&mut self) -> u16 {
        let level = scale_voice_level(self.current, i16::MAX as u16);
        self.current = 0;
        level
    }

    /// Returns `(waveform, silent)`. When no `AnalyserNode` sample could be observed
    /// (e.g. Web Audio unavailable), `silent` stays `false` to avoid false warnings.
    pub fn finish(&self) -> (Vec<u16>, bool) {
        let waveform = build_voice_waveform(&self.windows, self.loudest);
        let silent = self.observed && self.loudest == 0;
        (waveform, silent)
    }
}

/// Pure limit check matching `PLAN.md` §6.1 (30-second hint at 9:30, auto-stop at 10:00).
pub fn check_elapsed(elapsed: Duration, limits: RecordLimits) -> RecordLimitStatus {
    record_limit_status(elapsed, limits.longest, BROWSER_WARN_BEFORE)
}

/// Snapshot of the currently active browser recording slot for [`classify_control`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveTakeState {
    pub id: u64,
    pub stopping: bool,
    pub has_recorder: bool,
}

/// Pure routing decision for a [`RecordControl`] arriving from the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlDecision {
    /// Already stopping or finalizing (`arrayBuffer` / remux in flight): send no reply
    /// so a spontaneous `onstop` followed by `Stop` cannot discard a finished take.
    Ignore,
    /// Cancel and drop the active take synchronously (the engine already cleared it).
    CancelActive,
    /// Tell `MediaRecorder` to stop and arm the failsafe timer.
    StopActive,
    /// Drop a pending `getUserMedia` take (no recorder yet) and reply `Cancelled`.
    CancelPendingAndReply,
    /// Unknown `id` (neither active nor finalizing, e.g. dropped on `pagehide` before
    /// bfcache restore): reply `Cancelled` so the engine cannot stick in `Saving`.
    ReplyCancelled,
}

/// Decides how [`crate::voice_dom::VoiceRecorder`] handles `control` for `id`.
pub fn classify_control(
    control: RecordControl,
    active: Option<ActiveTakeState>,
    finishing_id: Option<u64>,
    id: u64,
) -> ControlDecision {
    match control {
        RecordControl::Cancel => match active {
            Some(take) if take.id == id => ControlDecision::CancelActive,
            Some(_) | None if finishing_id == Some(id) => ControlDecision::Ignore,
            Some(_) | None => ControlDecision::ReplyCancelled,
        },
        RecordControl::Stop => match active {
            Some(take) if take.id == id && take.stopping => ControlDecision::Ignore,
            Some(take) if take.id == id && take.has_recorder => ControlDecision::StopActive,
            Some(take) if take.id == id => ControlDecision::CancelPendingAndReply,
            Some(_) | None if finishing_id == Some(id) => ControlDecision::Ignore,
            Some(_) | None => ControlDecision::ReplyCancelled,
        },
    }
}

/// Maximum slice copied at once from a JS `Uint8Array` into wasm scratch memory when
/// feeding recorded WebM chunks into [`matrix_rat_engine::engine::WebmOpusStream`]
/// (`images N4`). Bounds both `scratch` and `remuxer`'s rolling EBML buffer to <= 64 KiB
/// even when a browser ignores the 1 s timeslice and delivers one large 16 MiB chunk.
pub const STREAM_SLICE_BYTES: usize = 64 * 1024;

/// Checks one recorded WebM chunk's byte length against `max_bytes`, skips empty chunks,
/// and streams non-empty chunks into `remuxer` in bounded [`STREAM_SLICE_BYTES`] slices.
pub fn feed_chunk_sliced(
    remuxer: &mut matrix_rat_engine::engine::WebmOpusStream,
    scratch: &mut Vec<u8>,
    total_len: usize,
    max_bytes: usize,
    fill: impl FnMut(usize, &mut [u8]),
) -> Result<(), RecordFailure> {
    if total_len > max_bytes {
        return Err(RecordFailure::TooLarge);
    }
    if total_len == 0 {
        return Ok(());
    }
    push_chunk_sliced(remuxer, scratch, total_len, fill)
}

/// Feeds a single WebM chunk of `total_len` bytes into `remuxer` in bounded
/// [`STREAM_SLICE_BYTES`] slices using `scratch`, calling `fill(offset, dst)` to populate
/// each slice without ever sizing `scratch` above [`STREAM_SLICE_BYTES`].
pub fn push_chunk_sliced(
    remuxer: &mut matrix_rat_engine::engine::WebmOpusStream,
    scratch: &mut Vec<u8>,
    total_len: usize,
    mut fill: impl FnMut(usize, &mut [u8]),
) -> Result<(), RecordFailure> {
    let mut offset = 0usize;
    while offset < total_len {
        let slice_len = (total_len - offset).min(STREAM_SLICE_BYTES);
        scratch.resize(slice_len, 0);
        fill(offset, scratch);
        remuxer.push(scratch).map_err(map_remux_error)?;
        offset += slice_len;
    }
    Ok(())
}

/// Validates the `Blob.size()` list collected from `MediaRecorder` before streaming chunks
/// into [`matrix_rat_engine::engine::WebmOpusStream`] (`A1-6`), returning the exact total
/// raw byte count to use as the Ogg pre-allocation hint (or `TooShort` / `TooLarge` before
/// reading a single byte into wasm).
pub fn plan_chunk_stream(chunk_sizes: &[f64], max_bytes: usize) -> Result<usize, RecordFailure> {
    let mut total = 0u64;
    for &raw_size in chunk_sizes {
        if !raw_size.is_finite() || raw_size < 0.0 || raw_size > (u64::MAX as f64) {
            return Err(RecordFailure::Encoder);
        }
        let size = raw_size as u64;
        total = total.checked_add(size).ok_or(RecordFailure::TooLarge)?;
        if total > max_bytes as u64 {
            return Err(RecordFailure::TooLarge);
        }
    }
    let total = usize::try_from(total).map_err(|_| RecordFailure::TooLarge)?;
    if total == 0 {
        return Err(RecordFailure::TooShort);
    }
    Ok(total)
}

/// Finalizes an already-remuxed [`Remuxed`] Ogg/Opus buffer (from either slice remuxing or
/// incremental [`matrix_rat_engine::engine::WebmOpusStream`]) into a [`Recording`].
pub fn finish_remuxed(
    remuxed: Remuxed,
    limits: RecordLimits,
    meter: &BrowserMeter,
    full: bool,
) -> Result<Recording, RecordFailure> {
    if !is_ogg_opus(&remuxed.ogg) {
        return Err(RecordFailure::NotOpus);
    }
    if remuxed.duration < limits.shortest {
        return Err(RecordFailure::TooShort);
    }
    let (waveform, silent) = meter.finish();
    Ok(Recording::from_bytes(
        remuxed.ogg,
        remuxed.duration,
        waveform,
        silent,
        full,
    ))
}

/// Validates and remuxes captured WebM/Opus bytes into a finished in-memory [`Recording`].
/// When `salvage` is `true` (used only by the stop-failsafe path when `onstop` did not
/// complete cleanly), trailing EOF truncation inside a `SimpleBlock` or `BlockGroup` stops
/// at the last complete block instead of discarding the whole take.
pub fn finish_recording(
    raw: &[u8],
    limits: RecordLimits,
    meter: &BrowserMeter,
    full: bool,
    salvage: bool,
) -> Result<Recording, RecordFailure> {
    if raw.is_empty() {
        return Err(RecordFailure::TooShort);
    }
    if raw.len() > limits.bytes {
        return Err(RecordFailure::TooLarge);
    }
    let remuxed = if salvage {
        remux_webm_opus_salvage(raw, limits.bytes)
    } else {
        remux_webm_opus(raw, limits.bytes)
    }
    .map_err(map_remux_error)?;
    finish_remuxed(remuxed, limits, meter, full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_mic_constraints_and_64_kbps_bitrate_fit_within_browser_cap() {
        assert_eq!(AUDIO_BITS_PER_SECOND, 64_000);
        assert_eq!(
            RAW_MIC_FALSE_CONSTRAINTS,
            ["echoCancellation", "noiseSuppression", "autoGainControl"]
        );
        // Full 10-minute take at 64 kbps (~4.8 MB) fits comfortably inside the 16 MiB cap.
        let limits = RecordLimits::browser();
        let ten_min_bytes = (u64::from(AUDIO_BITS_PER_SECOND) / 8) * limits.longest.as_secs();
        assert_eq!(ten_min_bytes, 4_800_000);
        assert!(ten_min_bytes < limits.bytes as u64);
    }

    #[test]
    fn maps_dom_and_remux_errors_without_raw_text() {
        assert_eq!(
            map_media_error("NotAllowedError"),
            RecordFailure::PermissionDenied
        );
        assert_eq!(
            map_media_error("SecurityError"),
            RecordFailure::PermissionDenied
        );
        assert_eq!(
            map_media_error("NotFoundError"),
            RecordFailure::NoMicrophone
        );
        assert_eq!(map_media_error("NotReadableError"), RecordFailure::MicBusy);
        assert_eq!(
            map_media_error("NotSupportedError"),
            RecordFailure::Unsupported
        );
        assert_eq!(map_media_error("UnknownError"), RecordFailure::Start);

        assert_eq!(
            map_remux_error(RemuxError::TooLarge),
            RecordFailure::TooLarge
        );
        assert_eq!(map_remux_error(RemuxError::NotOpus), RecordFailure::NotOpus);
        assert_eq!(map_remux_error(RemuxError::Empty), RecordFailure::TooShort);
        assert_eq!(
            map_remux_error(RemuxError::Malformed),
            RecordFailure::Encoder
        );
    }

    #[test]
    fn time_domain_peak_and_meter_handle_silence_and_loud_signal() {
        assert_eq!(peak_from_time_domain(&[]), 0);
        assert_eq!(peak_from_time_domain(&[128, 128, 128]), 0);
        assert_eq!(peak_from_time_domain(&[0]), i16::MAX as u16);
        assert!(peak_from_time_domain(&[255]) >= 32_500);
        assert_eq!(peak_from_time_domain(&[128, 192, 128]), 16_383);

        // Unobserved meter (no AudioContext) never triggers false silence warning.
        let empty = BrowserMeter::default();
        assert_eq!(empty.finish(), (Vec::new(), false));

        let mut silent = BrowserMeter::default();
        silent.push_peak(0);
        silent.push_peak(0);
        assert_eq!(silent.finish(), (vec![0, 0], true));

        let mut loud = BrowserMeter::default();
        for i in 0..250u16 {
            loud.push_peak(if i % 2 == 0 { 8_000 } else { 16_000 });
        }
        assert!(loud.take_level() > 0);
        assert_eq!(loud.take_level(), 0);
        let (bars, is_silent) = loud.finish();
        assert!(!is_silent);
        assert_eq!(bars.len(), 100);
        assert!(bars.iter().all(|&v| v == 1024));
    }

    #[test]
    fn ten_minute_limit_warns_at_nine_thirty_and_reaches_at_ten_minutes() {
        let limits = RecordLimits::browser();
        assert_eq!(
            check_elapsed(Duration::from_secs(569), limits),
            RecordLimitStatus::Ok
        );
        assert_eq!(
            check_elapsed(Duration::from_secs(570), limits),
            RecordLimitStatus::Warning { left_secs: 30 }
        );
        assert_eq!(
            check_elapsed(Duration::from_millis(599_100), limits),
            RecordLimitStatus::Warning { left_secs: 1 }
        );
        assert_eq!(
            check_elapsed(Duration::from_secs(600), limits),
            RecordLimitStatus::Reached
        );
    }

    #[test]
    fn sample_if_running_skips_suspended_context_and_avoids_false_silence() {
        let mut meter = BrowserMeter::default();
        // While suspended/interrupted (Safari/iOS WebKit), closure is not even invoked
        // and the meter stays unobserved (silent == false).
        meter.sample_if_running(false, || panic!("must not read while suspended"));
        assert_eq!(meter.finish(), (Vec::new(), false));

        // Once running, genuine flat silence (128) IS recorded and flagged silent.
        let mut running_silent = BrowserMeter::default();
        let flat = [128u8; 16];
        running_silent.sample_if_running(true, || &flat);
        assert_eq!(running_silent.finish(), (vec![0], true));

        // Suspended first, then resumed with audible input -> non-empty waveform, not silent.
        let loud = [128u8, 220, 40, 128];
        meter.sample_if_running(false, || &flat);
        meter.sample_if_running(true, || &loud);
        let (bars, silent) = meter.finish();
        assert!(!silent);
        assert_eq!(bars, vec![1024]);
    }

    #[test]
    fn classify_control_ignores_controls_for_finishing_take_and_replies_to_unknown_ids() {
        let running = Some(ActiveTakeState {
            id: 7,
            stopping: false,
            has_recorder: true,
        });
        let stopping = Some(ActiveTakeState {
            id: 7,
            stopping: true,
            has_recorder: true,
        });
        let pending = Some(ActiveTakeState {
            id: 7,
            stopping: false,
            has_recorder: false,
        });

        // Active take transitions.
        assert_eq!(
            classify_control(RecordControl::Stop, running, None, 7),
            ControlDecision::StopActive
        );
        assert_eq!(
            classify_control(RecordControl::Stop, stopping, None, 7),
            ControlDecision::Ignore
        );
        assert_eq!(
            classify_control(RecordControl::Stop, pending, None, 7),
            ControlDecision::CancelPendingAndReply
        );
        assert_eq!(
            classify_control(RecordControl::Cancel, running, None, 7),
            ControlDecision::CancelActive
        );

        // N1: spontaneous onstop removed `active` while finalize_take awaits arrayBuffer();
        // Stop or Cancel for that finalizing id MUST NOT reply Cancelled.
        assert_eq!(
            classify_control(RecordControl::Stop, None, Some(7), 7),
            ControlDecision::Ignore
        );
        assert_eq!(
            classify_control(RecordControl::Cancel, None, Some(7), 7),
            ControlDecision::Ignore
        );
        // A different id (e.g. stale bfcache take) still gets Cancelled.
        assert_eq!(
            classify_control(RecordControl::Stop, None, Some(7), 6),
            ControlDecision::ReplyCancelled
        );
        assert_eq!(
            classify_control(RecordControl::Cancel, None, Some(7), 6),
            ControlDecision::ReplyCancelled
        );
        // No active and no finishing take -> ReplyCancelled (Finding 2).
        assert_eq!(
            classify_control(RecordControl::Stop, None, None, 7),
            ControlDecision::ReplyCancelled
        );
        assert_eq!(
            classify_control(RecordControl::Cancel, None, None, 7),
            ControlDecision::ReplyCancelled
        );
        // Stale id while a newer recording is active -> ReplyCancelled (ignored by engine).
        assert_eq!(
            classify_control(RecordControl::Stop, running, None, 6),
            ControlDecision::ReplyCancelled
        );
    }

    #[test]
    fn finish_recording_rejects_empty_oversized_short_and_corrupt() {
        let limits = RecordLimits::browser();
        let meter = BrowserMeter::default();
        assert_eq!(
            finish_recording(&[], limits, &meter, false, false).unwrap_err(),
            RecordFailure::TooShort
        );
        assert_eq!(
            finish_recording(b"not webm", limits, &meter, false, false).unwrap_err(),
            RecordFailure::Encoder
        );
        let tiny_limit = RecordLimits { bytes: 4, ..limits };
        assert_eq!(
            finish_recording(b"12345", tiny_limit, &meter, false, false).unwrap_err(),
            RecordFailure::TooLarge
        );
        let mut webm = Vec::new();
        for b in CHROMIUM_WEBM_300MS_HEX
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>()
            .as_chunks::<2>()
            .0
        {
            webm.push(u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap());
        }
        let short_ok = RecordLimits {
            shortest: Duration::from_millis(200),
            ..limits
        };
        // N3 + 7(c): cut strictly mid-SimpleBlock inside cluster 3 (bytes 232..261 hold
        // cluster 3 and its 5th 60 ms packet). Normal mode rejects truncation; failsafe
        // salvage keeps the 4 complete 60 ms packets (240 ms exact).
        let mid_block = &webm[..webm.len() - 5];
        assert_eq!(
            finish_recording(mid_block, short_ok, &meter, false, false).unwrap_err(),
            RecordFailure::Encoder
        );
        let salvaged =
            finish_recording(mid_block, short_ok, &meter, false, true).expect("salvaged mid-block");
        assert_eq!(salvaged.duration, Duration::from_millis(240));
        assert!(!salvaged.silent);

        // Salvage still rejects truncation inside the EBML/Tracks header.
        assert_eq!(
            finish_recording(&webm[..40], short_ok, &meter, false, true).unwrap_err(),
            RecordFailure::Encoder
        );
        // Salvage still enforces shortest duration once truncated below `shortest`.
        assert_eq!(
            finish_recording(&webm[..195], short_ok, &meter, false, true).unwrap_err(),
            RecordFailure::TooShort
        );

        // Streaming chunk-by-chunk path (`A1-6`) matches `finish_recording` identically and
        // rejects empty / oversized / non-finite chunk lists before allocating.
        assert_eq!(
            plan_chunk_stream(&[], limits.bytes),
            Err(RecordFailure::TooShort)
        );
        assert_eq!(
            plan_chunk_stream(&[0.0, 0.0], limits.bytes),
            Err(RecordFailure::TooShort)
        );
        assert_eq!(
            plan_chunk_stream(&[1024.0, (limits.bytes as f64)], limits.bytes),
            Err(RecordFailure::TooLarge)
        );
        assert_eq!(
            plan_chunk_stream(&[f64::NAN], limits.bytes),
            Err(RecordFailure::Encoder)
        );
        assert_eq!(plan_chunk_stream(&[100.0, 161.0], limits.bytes), Ok(261));

        let expected_remux = remux_webm_opus(&webm, short_ok.bytes).unwrap();
        let expected = finish_recording(&webm, short_ok, &meter, false, false).unwrap();
        let mut stream = matrix_rat_engine::engine::WebmOpusStream::new(
            short_ok.bytes,
            short_ok.bytes,
            webm.len(),
        );
        for chunk in webm.chunks(37) {
            stream.push(chunk).unwrap();
        }
        let remuxed = stream.finish(false).unwrap();
        assert_eq!(remuxed.ogg, expected_remux.ogg);
        let streamed = finish_remuxed(remuxed, short_ok, &meter, false).unwrap();
        assert_eq!(streamed.size, expected.size);
        assert_eq!(streamed.duration, expected.duration);
        assert_eq!(streamed.waveform, expected.waveform);

        // Production streaming path (`plan_chunk_stream` + `push_chunk_sliced` +
        // `WebmOpusStream::finish` + `finish_remuxed`) enforces all short / empty /
        // mid-block salvage / header-cut `[..40]` / too-short `[..195]` / garbage /
        // oversized cases identically to `finish_recording` (`images N5`).
        let run_stream = |chunks: &[&[u8]], lim: RecordLimits, salvage: bool| {
            let sizes: Vec<f64> = chunks.iter().map(|c| c.len() as f64).collect();
            let total_hint = plan_chunk_stream(&sizes, lim.bytes)?;
            let mut remuxer =
                matrix_rat_engine::engine::WebmOpusStream::new(lim.bytes, lim.bytes, total_hint);
            let mut scratch = Vec::new();
            for chunk in chunks {
                push_chunk_sliced(&mut remuxer, &mut scratch, chunk.len(), |off, dst| {
                    dst.copy_from_slice(&chunk[off..off + dst.len()]);
                })?;
            }
            let out = remuxer.finish(salvage).map_err(map_remux_error)?;
            finish_remuxed(out, lim, &meter, false)
        };
        assert_eq!(
            run_stream(&[], limits, false).unwrap_err(),
            RecordFailure::TooShort
        );
        assert_eq!(
            run_stream(&[b"not webm"], limits, false).unwrap_err(),
            RecordFailure::Encoder
        );
        assert_eq!(
            run_stream(&[b"12345"], tiny_limit, false).unwrap_err(),
            RecordFailure::TooLarge
        );
        // Mid-block truncation: rejected strictly, salvaged to exact 240 ms when failsafe.
        let mid_chunks: Vec<&[u8]> = mid_block.chunks(29).collect();
        assert_eq!(
            run_stream(&mid_chunks, short_ok, false).unwrap_err(),
            RecordFailure::Encoder
        );
        let stream_salvaged =
            run_stream(&mid_chunks, short_ok, true).expect("streamed mid-block salvage");
        assert_eq!(stream_salvaged.duration, Duration::from_millis(240));
        assert_eq!(stream_salvaged.size, salvaged.size);
        // Header cut `[..40]` still fails in salvage mode.
        assert_eq!(
            run_stream(&[&webm[..40]], short_ok, true).unwrap_err(),
            RecordFailure::Encoder
        );
        // Too-short `[..195]` still fails with TooShort in salvage mode.
        assert_eq!(
            run_stream(&[&webm[..195]], short_ok, true).unwrap_err(),
            RecordFailure::TooShort
        );
    }

    /// Discriminates `images N4`: pushing a single 2 MiB WebM chunk (as from a browser
    /// that ignores `MediaRecorder.start(1000)`) through `push_chunk_sliced` keeps BOTH
    /// `scratch` and the remuxer's rolling buffer `<= 64 KiB` (+ one partial block) and
    /// produces byte-for-byte identical Ogg output vs `remux_webm_opus`.
    #[test]
    fn push_chunk_sliced_avoids_double_copy_on_single_multi_megabyte_chunk() {
        // Replicate cluster 1 of the Chromium fixture enough times to exceed 2 MiB.
        let mut base = Vec::new();
        for b in CHROMIUM_WEBM_300MS_HEX
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>()
            .as_chunks::<2>()
            .0
        {
            base.push(u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap());
        }
        // Cluster starts at EBML id 0x1F 0x43 0xB6 0x75.
        let cluster_start = base
            .windows(4)
            .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
            .unwrap();
        let next_cluster = base[cluster_start + 4..]
            .windows(4)
            .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
            .unwrap()
            + cluster_start
            + 4;
        let one_cluster = &base[cluster_start..next_cluster];
        let mut big_webm = base[..cluster_start].to_vec();
        while big_webm.len() < 2 * 1024 * 1024 {
            big_webm.extend_from_slice(one_cluster);
        }

        let expected =
            remux_webm_opus(&big_webm, 16 * 1024 * 1024).expect("slice remux of 2 MiB WebM");
        let mut remuxer = matrix_rat_engine::engine::WebmOpusStream::new(
            16 * 1024 * 1024,
            16 * 1024 * 1024,
            big_webm.len(),
        );
        let mut scratch = Vec::new();
        push_chunk_sliced(&mut remuxer, &mut scratch, big_webm.len(), |off, dst| {
            dst.copy_from_slice(&big_webm[off..off + dst.len()]);
        })
        .expect("sliced push");
        assert!(
            scratch.capacity() <= STREAM_SLICE_BYTES,
            "scratch grew to {} bytes (expected <= {STREAM_SLICE_BYTES})",
            scratch.capacity()
        );
        assert!(
            remuxer.peak_buf_bytes() <= STREAM_SLICE_BYTES + 4096,
            "remuxer rolling buffer grew to {} bytes",
            remuxer.peak_buf_bytes()
        );
        let got = remuxer.finish(false).expect("stream finish");
        assert_eq!(got.ogg, expected.ogg);
        assert_eq!(got.duration, expected.duration);
        assert_eq!(got.packets, expected.packets);
    }

    #[test]
    fn feed_chunk_sliced_enforces_size_limit_empty_skip_and_slice_boundaries() {
        let mut base = Vec::new();
        for b in CHROMIUM_WEBM_300MS_HEX
            .bytes()
            .filter(|b| !b.is_ascii_whitespace())
            .collect::<Vec<_>>()
            .as_chunks::<2>()
            .0
        {
            base.push(u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap());
        }
        let cluster_start = base
            .windows(4)
            .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
            .unwrap();
        let next_cluster = base[cluster_start + 4..]
            .windows(4)
            .position(|w| w == [0x1F, 0x43, 0xB6, 0x75])
            .unwrap()
            + cluster_start
            + 4;
        let one_cluster = &base[cluster_start..next_cluster];
        let mut payload = base[..cluster_start].to_vec();
        while payload.len() < STREAM_SLICE_BYTES + 1 {
            payload.extend_from_slice(one_cluster);
        }

        let max_bytes = 256 * 1024;
        let mut remuxer =
            matrix_rat_engine::engine::WebmOpusStream::new(max_bytes, max_bytes, payload.len());
        let mut scratch = Vec::new();

        // Empty chunk: no-op, never invokes fill.
        feed_chunk_sliced(&mut remuxer, &mut scratch, 0, max_bytes, |_, _| {
            panic!("empty chunk must not copy bytes");
        })
        .expect("empty chunk skipped");

        // Oversized single chunk: fails immediately without invoking fill.
        assert_eq!(
            feed_chunk_sliced(
                &mut remuxer,
                &mut scratch,
                max_bytes + 1,
                max_bytes,
                |_, _| panic!("oversized chunk must not copy bytes"),
            )
            .unwrap_err(),
            RecordFailure::TooLarge
        );

        // Exact 64 KiB slice -> one fill call of (0, 65536).
        let exact_prefix = &payload[..STREAM_SLICE_BYTES];
        let mut exact_calls = Vec::new();
        feed_chunk_sliced(
            &mut remuxer,
            &mut scratch,
            exact_prefix.len(),
            max_bytes,
            |off, dst| {
                exact_calls.push((off, dst.len()));
                dst.copy_from_slice(&exact_prefix[off..off + dst.len()]);
            },
        )
        .expect("exact slice accepted");
        assert_eq!(exact_calls, vec![(0, STREAM_SLICE_BYTES)]);

        // 64 KiB + 1 chunk -> splits into (0, 65536) and (65536, 1) without growing scratch past 64 KiB.
        let mut remuxer2 =
            matrix_rat_engine::engine::WebmOpusStream::new(max_bytes, max_bytes, payload.len());
        let mut scratch2 = Vec::new();
        let over_one = &payload[..STREAM_SLICE_BYTES + 1];
        let mut split_calls = Vec::new();
        feed_chunk_sliced(
            &mut remuxer2,
            &mut scratch2,
            over_one.len(),
            max_bytes,
            |off, dst| {
                split_calls.push((off, dst.len()));
                dst.copy_from_slice(&over_one[off..off + dst.len()]);
            },
        )
        .expect("over-one-slice chunk accepted");
        assert_eq!(
            split_calls,
            vec![(0, STREAM_SLICE_BYTES), (STREAM_SLICE_BYTES, 1)]
        );
        assert!(scratch2.capacity() <= STREAM_SLICE_BYTES);

        // Feeding the remaining tail finishes cleanly and matches full remux.
        let tail = &payload[STREAM_SLICE_BYTES + 1..];
        feed_chunk_sliced(
            &mut remuxer2,
            &mut scratch2,
            tail.len(),
            max_bytes,
            |off, dst| {
                dst.copy_from_slice(&tail[off..off + dst.len()]);
            },
        )
        .expect("tail accepted");
        let expected = remux_webm_opus(&payload, max_bytes).expect("reference remux");
        let got = remuxer2.finish(false).expect("stream finish");
        assert_eq!(got.ogg, expected.ogg);
    }

    const CHROMIUM_WEBM_300MS_HEX: &str = "\
1a45dfa39f4286810142f7810142f2810442f381084282847765626d4287810442858102\
1853806701ffffffffffffff\
1549a966992ad7b1830f42404d80864368726f6d655741864368726f6d65\
1654ae6bbfaebdd7810173c587d016ff484c098b8381028686415f4f505553\
63a2934f707573486561640101000080bb0000000000e18db584473b80009f810162648120\
1f43b67501ffffffffffffffe78100a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe78178a38c81000080fb03fffefffefffea38c81003c80fb03fffefffefffe\
1f43b67501ffffffffffffffe781f0a38c81000080fb03fffefffefffe";
}
