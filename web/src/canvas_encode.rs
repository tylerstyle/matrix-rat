//! Pure rules for browser off-thread canvas encoding (`encode_dom`): validating the
//! staged worker script name, bounded strict RFC 4648 decoding of `toDataURL` fallbacks,
//! and worker reply / fallback state transitions. Tested natively in
//! `cargo test -p matrix-rat-web`.

use std::time::Duration;

/// Per-job time limit for the off-thread encode worker before terminating it and falling
/// back to `HTMLCanvasElement.toDataURL` (if the caller's overall deadline still has time
/// left). Protects against a slow first fetch of `encode_worker.js` or a stalled worker
/// consuming the entire 3 s poster / 5 s photo budget.
pub const WORKER_JOB_TIMEOUT: Duration = Duration::from_secs(1);

/// Caps a single worker attempt at [`WORKER_JOB_TIMEOUT`] while never exceeding the
/// caller's `remaining` time before `deadline`.
pub fn worker_budget(remaining: Duration) -> Duration {
    remaining.min(WORKER_JOB_TIMEOUT)
}

/// Validates `<meta name="encode-worker" content="encode-worker-<16hex>.js" />`.
pub fn parse_encode_worker_meta(raw: &str) -> Option<&str> {
    let hex = raw.strip_prefix("encode-worker-")?.strip_suffix(".js")?;
    if hex.len() != 16 || !hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    Some(raw)
}

/// Exact base64 character length ceiling required to encode `max_bytes`.
pub const fn max_base64_len(max_bytes: usize) -> usize {
    max_bytes.div_ceil(3).saturating_mul(4)
}

/// Parses and decodes a `data:<expected_mime>;base64,<payload>` URL strictly without
/// allocating when oversized or malformed. Rejects empty payloads, wrong MIME types,
/// non-multiple-of-4 lengths, whitespace, URL-safe base64 characters, misplaced `=`,
/// non-zero unused padding bits, and decoded outputs exceeding `max_bytes`.
pub fn parse_data_url(url: &str, expected_mime: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if expected_mime.is_empty() {
        return None;
    }
    let rest = url.strip_prefix("data:")?;
    let (mime, after_mime) = rest.split_at_checked(expected_mime.len())?;
    if !mime.eq_ignore_ascii_case(expected_mime) {
        return None;
    }
    let payload = after_mime.strip_prefix(";base64,")?;
    if payload.is_empty() || payload.len() > max_base64_len(max_bytes) {
        return None;
    }
    let bytes = payload.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let pad = if bytes.ends_with(b"==") {
        2
    } else if bytes.ends_with(b"=") {
        1
    } else {
        0
    };
    let out_len = (bytes.len() / 4).checked_mul(3)?.checked_sub(pad)?;
    if out_len == 0 || out_len > max_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(out_len);
    let (chunks, _) = bytes.as_chunks::<4>();
    let last_idx = chunks.len() - 1;
    for (idx, &[c0, c1, c2, c3]) in chunks.iter().enumerate() {
        let v0 = b64_val(c0)?;
        let v1 = b64_val(c1)?;
        if idx < last_idx {
            let v2 = b64_val(c2)?;
            let v3 = b64_val(c3)?;
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
            out.push((v2 << 6) | v3);
        } else {
            match (c2, c3) {
                (b'=', b'=') => {
                    if (v1 & 0x0f) != 0 {
                        return None;
                    }
                    out.push((v0 << 2) | (v1 >> 4));
                }
                (_, b'=') => {
                    let v2 = b64_val(c2)?;
                    if (v2 & 0x03) != 0 {
                        return None;
                    }
                    out.push((v0 << 2) | (v1 >> 4));
                    out.push((v1 << 4) | (v2 >> 2));
                }
                _ => {
                    let v2 = b64_val(c2)?;
                    let v3 = b64_val(c3)?;
                    out.push((v0 << 2) | (v1 >> 4));
                    out.push((v1 << 4) | (v2 >> 2));
                    out.push((v2 << 6) | v3);
                }
            }
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Some(out)
}

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Whether the dedicated `OffscreenCanvas` encode worker can still be used on this page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EncodeBackend {
    #[default]
    Available,
    Unsupported,
}

impl EncodeBackend {
    pub fn can_use_worker(self) -> bool {
        self == Self::Available
    }

    pub fn mark_unsupported(&mut self) {
        *self = Self::Unsupported;
    }
}

/// Tracks whether the worker backend is supported and whether it has ever completed a job.
/// A worker `"error"` event before any success permanently marks the backend unsupported
/// so later uploads skip spawning a broken worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkerHealth {
    backend: EncodeBackend,
    ever_succeeded: bool,
}

impl WorkerHealth {
    pub fn can_use_worker(self) -> bool {
        self.backend.can_use_worker()
    }

    pub fn backend(self) -> EncodeBackend {
        self.backend
    }

    pub fn on_success(&mut self) {
        self.ever_succeeded = true;
    }

    pub fn on_unsupported(&mut self) {
        self.backend.mark_unsupported();
    }

    /// Handles a worker-level `"error"` / `"messageerror"` event. Returns `true` when the
    /// worker had never succeeded yet (so the backend is now permanently `Unsupported`).
    pub fn on_worker_error(&mut self) -> bool {
        if !self.ever_succeeded {
            self.backend.mark_unsupported();
            true
        } else {
            false
        }
    }
}

/// Decoded status word from the worker message payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerStatus {
    Ok,
    Oversized,
    Unsupported,
    Error,
}

pub fn parse_worker_status(raw: &str) -> WorkerStatus {
    match raw {
        "ok" => WorkerStatus::Ok,
        "oversized" => WorkerStatus::Oversized,
        "unsupported" => WorkerStatus::Unsupported,
        _ => WorkerStatus::Error,
    }
}

/// Outcome of one worker encode request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkerReply {
    Ok(Vec<u8>),
    Oversized,
    Unsupported,
    Error,
    TimedOut,
}

/// Next step after a worker encode request finishes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeOutcome {
    Bytes(Vec<u8>),
    /// Stop without falling back (e.g. encoded output already exceeded the byte cap or
    /// the deadline is exhausted).
    Stop,
    /// Fall back to `HTMLCanvasElement.toDataURL`.
    FallbackDataUrl,
}

/// Applies `reply` to `health` and decides whether to return bytes, stop, or fall back to
/// `toDataURL`. Never falls back on [`WorkerReply::Oversized`]. A timeout before any
/// worker success marks the backend unsupported, matching [`WorkerHealth::on_worker_error`].
pub fn classify_worker_reply(
    reply: WorkerReply,
    health: &mut WorkerHealth,
    has_time_left: bool,
) -> EncodeOutcome {
    match reply {
        WorkerReply::Ok(bytes) => {
            health.on_success();
            EncodeOutcome::Bytes(bytes)
        }
        WorkerReply::Oversized => EncodeOutcome::Stop,
        WorkerReply::Unsupported => {
            health.on_unsupported();
            if has_time_left {
                EncodeOutcome::FallbackDataUrl
            } else {
                EncodeOutcome::Stop
            }
        }
        WorkerReply::TimedOut => {
            health.on_worker_error();
            if has_time_left {
                EncodeOutcome::FallbackDataUrl
            } else {
                EncodeOutcome::Stop
            }
        }
        WorkerReply::Error => {
            if has_time_left {
                EncodeOutcome::FallbackDataUrl
            } else {
                EncodeOutcome::Stop
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_encode_worker_meta_accepts_only_hashed_script_name() {
        let valid = "encode-worker-0123456789abcdef.js";
        assert_eq!(parse_encode_worker_meta(valid), Some(valid));
        for bad in [
            "",
            "encode-worker-0123456789abcde.js",
            "encode-worker-0123456789abcdef0.js",
            "encode-worker-0123456789ABCDEf.js",
            "encode-worker-0123456789abcdeg.js",
            "./encode-worker-0123456789abcdef.js",
            "/encode-worker-0123456789abcdef.js",
            "encode-worker-0123456789abcdef.js?x=1",
            "encode-worker-0123456789abcdef.js ",
            "../encode-worker-0123456789abcdef.js",
        ] {
            assert_eq!(parse_encode_worker_meta(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn max_base64_len_matches_exact_rfc4648_lengths() {
        assert_eq!(max_base64_len(0), 0);
        assert_eq!(max_base64_len(1), 4);
        assert_eq!(max_base64_len(2), 4);
        assert_eq!(max_base64_len(3), 4);
        assert_eq!(max_base64_len(4), 8);
        assert_eq!(max_base64_len(1024 * 1024), 1_398_104);
        assert_eq!(max_base64_len(usize::MAX), usize::MAX);
    }

    #[test]
    fn parse_data_url_decodes_valid_jpeg_png_and_padding_variants() {
        // 3 bytes (no padding): [0xff, 0xd8, 0xff] -> "/9j/"
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j/", "image/jpeg", 3),
            Some(vec![0xff, 0xd8, 0xff])
        );
        // Uppercase MIME matches ASCII case-insensitively.
        assert_eq!(
            parse_data_url("data:IMAGE/JPEG;base64,/9j/", "image/jpeg", 10),
            Some(vec![0xff, 0xd8, 0xff])
        );
        // 1 byte (== padding): [0x89] -> "iQ=="
        assert_eq!(
            parse_data_url("data:image/png;base64,iQ==", "image/png", 1),
            Some(vec![0x89])
        );
        // 2 bytes (= padding): [0x89, 0x50] -> "iVA="
        assert_eq!(
            parse_data_url("data:image/png;base64,iVA=", "image/png", 2),
            Some(vec![0x89, 0x50])
        );
        // Multi-chunk PNG signature (8 bytes): [137, 80, 78, 71, 13, 10, 26, 10]
        assert_eq!(
            parse_data_url("data:image/png;base64,iVBORw0KGgo=", "image/png", 8),
            Some(vec![137, 80, 78, 71, 13, 10, 26, 10])
        );
        // Full 64-symbol alphabet coverage.
        assert_eq!(
            parse_data_url("data:image/png;base64,+/8=", "image/png", 2),
            Some(vec![0xfb, 0xff])
        );
    }

    #[test]
    fn parse_data_url_rejects_wrong_mime_oversized_and_corrupt_base64() {
        // Wrong or missing MIME / prefix / scheme.
        assert_eq!(
            parse_data_url("data:image/png;base64,/9j/", "image/jpeg", 10),
            None
        );
        assert_eq!(parse_data_url("data:image/jpeg;base64,/9j/", "", 10), None);
        assert_eq!(
            parse_data_url("DATA:image/jpeg;base64,/9j/", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg,/9j/", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url(
                "data:image/jpeg;charset=utf-8;base64,/9j/",
                "image/jpeg",
                10
            ),
            None
        );
        // Non-ASCII character straddling expected_mime.len() does not panic.
        assert_eq!(
            parse_data_url("data:ééééé;base64,/9j/", "image/jpeg", 10),
            None
        );

        // Empty payload.
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,", "image/jpeg", 10),
            None
        );

        // Oversized payload rejected (including when length fits max_base64_len(max_bytes)
        // but decoded byte length exceeds max_bytes).
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j/", "image/jpeg", 2),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j/AAAA", "image/jpeg", 3),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,iVA=", "image/png", 1),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,iQ==", "image/png", 0),
            None
        );

        // Invalid length, chars, whitespace, URL-safe alphabet.
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j\n", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg;base64, /9j/", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,-9j_", "image/jpeg", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/jpeg;base64,/9j!", "image/jpeg", 10),
            None
        );

        // Misplaced or excessive padding.
        assert_eq!(
            parse_data_url("data:image/png;base64,iQ==AAAA", "image/png", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,iVA=AAAA", "image/png", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,i=AA", "image/png", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,=AAA", "image/png", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,i===", "image/png", 10),
            None
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,====", "image/png", 10),
            None
        );

        // Non-zero unused trailing padding bits.
        // 1 byte with ==: low 4 bits of v1 must be 0 ('Q' = 16 -> 0x10 OK, 'R' = 17 -> bad).
        assert_eq!(
            parse_data_url("data:image/png;base64,iR==", "image/png", 10),
            None
        );
        // 2 bytes with =: low 2 bits of v2 must be 0 ('A' = 0 -> OK, 'B' = 1 -> bad).
        assert_eq!(
            parse_data_url("data:image/png;base64,iVB=", "image/png", 10),
            None
        );
    }

    #[test]
    fn worker_reply_and_health_transitions() {
        assert_eq!(parse_worker_status("ok"), WorkerStatus::Ok);
        assert_eq!(parse_worker_status("oversized"), WorkerStatus::Oversized);
        assert_eq!(
            parse_worker_status("unsupported"),
            WorkerStatus::Unsupported
        );
        assert_eq!(parse_worker_status("error"), WorkerStatus::Error);
        assert_eq!(parse_worker_status("unexpected"), WorkerStatus::Error);

        // Oversized NEVER falls back to toDataURL.
        let mut health = WorkerHealth::default();
        assert_eq!(
            classify_worker_reply(WorkerReply::Oversized, &mut health, true),
            EncodeOutcome::Stop
        );
        assert!(health.can_use_worker());

        // Error with time left falls back without marking Unsupported; without time stops.
        assert_eq!(
            classify_worker_reply(WorkerReply::Error, &mut health, true),
            EncodeOutcome::FallbackDataUrl
        );
        assert!(health.can_use_worker());
        assert_eq!(
            classify_worker_reply(WorkerReply::Error, &mut health, false),
            EncodeOutcome::Stop
        );

        // Worker error AFTER a success keeps worker Available.
        assert_eq!(
            classify_worker_reply(WorkerReply::Ok(vec![1, 2, 3]), &mut health, true),
            EncodeOutcome::Bytes(vec![1, 2, 3])
        );
        assert!(!health.on_worker_error());
        assert!(health.can_use_worker());

        // Worker error BEFORE any success permanently marks Unsupported.
        let mut fresh = WorkerHealth::default();
        assert!(fresh.on_worker_error());
        assert_eq!(fresh.backend(), EncodeBackend::Unsupported);
        assert!(!fresh.can_use_worker());

        // Unsupported reply marks Unsupported and falls back only if time remains.
        let mut unsup = WorkerHealth::default();
        assert_eq!(
            classify_worker_reply(WorkerReply::Unsupported, &mut unsup, true),
            EncodeOutcome::FallbackDataUrl
        );
        assert!(!unsup.can_use_worker());
        assert_eq!(
            classify_worker_reply(WorkerReply::Unsupported, &mut unsup, false),
            EncodeOutcome::Stop
        );

        // Worker budget caps each attempt at WORKER_JOB_TIMEOUT without exceeding remaining.
        assert_eq!(worker_budget(Duration::from_secs(5)), WORKER_JOB_TIMEOUT);
        assert_eq!(worker_budget(Duration::from_secs(3)), WORKER_JOB_TIMEOUT);
        assert_eq!(
            worker_budget(Duration::from_millis(400)),
            Duration::from_millis(400)
        );
        assert_eq!(worker_budget(Duration::ZERO), Duration::ZERO);

        // TimedOut before any success marks Unsupported and falls back while time remains.
        let mut hung_fresh = WorkerHealth::default();
        assert_eq!(
            classify_worker_reply(WorkerReply::TimedOut, &mut hung_fresh, true),
            EncodeOutcome::FallbackDataUrl
        );
        assert_eq!(hung_fresh.backend(), EncodeBackend::Unsupported);
        assert!(!hung_fresh.can_use_worker());

        // TimedOut with no time left stops, still latching Unsupported on a fresh worker.
        let mut hung_late = WorkerHealth::default();
        assert_eq!(
            classify_worker_reply(WorkerReply::TimedOut, &mut hung_late, false),
            EncodeOutcome::Stop
        );
        assert!(!hung_late.can_use_worker());

        // TimedOut AFTER a prior success falls back to toDataURL without latching Unsupported.
        let mut hung_warm = WorkerHealth::default();
        assert_eq!(
            classify_worker_reply(WorkerReply::Ok(vec![4, 5]), &mut hung_warm, true),
            EncodeOutcome::Bytes(vec![4, 5])
        );
        assert_eq!(
            classify_worker_reply(WorkerReply::TimedOut, &mut hung_warm, true),
            EncodeOutcome::FallbackDataUrl
        );
        assert!(hung_warm.can_use_worker());
    }
}
