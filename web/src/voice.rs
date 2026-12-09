//! Pure rules for opt-in browser voice recording (`MediaRecorder` `audio/webm;codecs=opus`
//! -> RFC 7845 `audio/ogg` remux), tested natively.

use std::time::Duration;

use matrix_rat_engine::engine::{
    BROWSER_WARN_BEFORE, RecordFailure, RecordLimitStatus, RecordLimits, Recording, RemuxError,
    build_voice_waveform, is_ogg_opus, record_limit_status, remux_webm_opus, scale_voice_level,
};

/// Container/codec requested from `MediaRecorder` (supported by Chromium, Firefox, and
/// Safari/iOS WebKit since 18.4).
pub const MIME_TYPE: &str = "audio/webm;codecs=opus";

/// Target voice bitrate (`32 kbps` ~= 240 KB/min, ~2.4 MB for a full 10-minute message).
pub const AUDIO_BITS_PER_SECOND: u32 = 32_000;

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
pub const STOP_FALLBACK_MS: u64 = 2_000;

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

/// Validates and remuxes captured WebM/Opus bytes into a finished in-memory [`Recording`].
pub fn finish_recording(
    raw: &[u8],
    limits: RecordLimits,
    meter: &BrowserMeter,
    full: bool,
) -> Result<Recording, RecordFailure> {
    if raw.is_empty() {
        return Err(RecordFailure::TooShort);
    }
    if raw.len() > limits.bytes {
        return Err(RecordFailure::TooLarge);
    }
    let remuxed = remux_webm_opus(raw, limits.bytes).map_err(map_remux_error)?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn finish_recording_rejects_empty_oversized_short_and_corrupt() {
        let limits = RecordLimits::browser();
        let meter = BrowserMeter::default();
        assert_eq!(
            finish_recording(&[], limits, &meter, false).unwrap_err(),
            RecordFailure::TooShort
        );
        assert_eq!(
            finish_recording(b"not webm", limits, &meter, false).unwrap_err(),
            RecordFailure::Encoder
        );
        let tiny_limit = RecordLimits { bytes: 4, ..limits };
        assert_eq!(
            finish_recording(b"12345", tiny_limit, &meter, false).unwrap_err(),
            RecordFailure::TooLarge
        );
        // When AudioContext stays suspended (zero observed samples), finish() must NOT
        // claim "Only silence was recorded".
        let (bars, silent) = meter.finish();
        assert!(bars.is_empty() && !silent);
        // Concatenated timeslice chunks (used by both onstop and the 2 s stop failsafe)
        // remux cleanly when split mid-stream across chunk boundaries.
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
        let (c1, c2) = webm.split_at(140);
        let joined = [c1, c2].concat();
        let short_ok = RecordLimits {
            shortest: Duration::from_millis(200),
            ..limits
        };
        let salvaged = finish_recording(&joined, short_ok, &meter, false).expect("salvaged chunks");
        assert_eq!(salvaged.duration, Duration::from_millis(300));
        assert!(!salvaged.silent);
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
