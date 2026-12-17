//! What a browser plays for video messages: size caps, container/codec probing
//! (`canPlayType`, once at page start), byte sniffing, overlay view state, and messages
//! back from the `<video>` element.
//!
//! Unlike audio, video stays inside an interactive overlay above the chat with the
//! browser's native controls (`controls`, `playsinline`). Any unsupported codec, audio-only
//! `0x0` decode, over-cap file, or transfer error becomes a plain-language message with
//! "Download original" instead of a silent black box.

use std::fmt;

/// Maximum in-memory video size on phones (`coarse_pointer == true`): 100 MB (decimal),
/// matching [`crate::files::LARGE_FILE`]. Encrypted videos are decrypted whole in memory
/// before being copied once into a JS `Blob`.
pub const PHONE_MAX_FILE: u64 = crate::files::LARGE_FILE;

/// Maximum in-memory video size on desktop browsers: 250 MB (decimal), matching
/// [`crate::files::DESKTOP_DOWNLOAD_LIMIT`].
///
/// While decrypting an encrypted video in 32-bit wasm linear memory, both ciphertext and
/// plaintext sit in wasm memory at once (~2× file size, up to ~500 MB — retained by wasm
/// linear memory for the tab's lifetime because wasm memory does not shrink), followed by
/// one copy from a `Uint8Array::view` directly into the browser's `Blob` before dropping
/// the plaintext `Vec`. Streaming fetch reads small chunks so no full-file JS buffer sits
/// alongside wasm memory.
pub const DESKTOP_MAX_FILE: u64 = crate::files::DESKTOP_DOWNLOAD_LIMIT;

/// Active video size ceiling in bytes for the current pointer class.
pub const fn max_file(phone: bool) -> u64 {
    crate::files::browser_download_limit(phone)
}

/// A kind of video file the browser's `<video>` element is asked about at start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// MP4 container (`.mp4`, `.m4v`), without an explicit HEVC codec parameter.
    Mp4,
    /// MP4 explicitly labelled with an HEVC / H.265 codec parameter (`hvc1`/`hev1`).
    Mp4Hevc,
    Webm,
    Ogg,
    /// Apple QuickTime container (`.mov`).
    QuickTime,
    Matroska,
    Avi,
    Mpeg,
}

impl Format {
    pub const ALL: [Format; 8] = [
        Format::Mp4,
        Format::Mp4Hevc,
        Format::Webm,
        Format::Ogg,
        Format::QuickTime,
        Format::Matroska,
        Format::Avi,
        Format::Mpeg,
    ];

    /// What the browser is asked (`video.canPlayType`).
    pub fn probe(self) -> &'static str {
        match self {
            Format::Mp4 => "video/mp4",
            Format::Mp4Hevc => "video/mp4; codecs=\"hvc1.1.6.L93.B0\"",
            Format::Webm => "video/webm",
            Format::Ogg => "video/ogg",
            Format::QuickTime => "video/quicktime",
            Format::Matroska => "video/x-matroska",
            Format::Avi => "video/x-msvideo",
            Format::Mpeg => "video/mpeg",
        }
    }

    /// Fixed container MIME type for `new Blob([bytes], { type })` — never the sender's
    /// raw string.
    pub fn blob_type(self) -> &'static str {
        match self {
            Format::Mp4 | Format::Mp4Hevc => "video/mp4",
            Format::Webm => "video/webm",
            Format::Ogg => "video/ogg",
            Format::QuickTime => "video/quicktime",
            Format::Matroska => "video/x-matroska",
            Format::Avi => "video/x-msvideo",
            Format::Mpeg => "video/mpeg",
        }
    }

    /// Short human-readable name shown in unsupported-format messages.
    pub fn name(self) -> &'static str {
        match self {
            Format::Mp4 => "MP4",
            Format::Mp4Hevc => "HEVC (H.265)",
            Format::Webm => "WebM",
            Format::Ogg => "Ogg",
            Format::QuickTime => "QuickTime",
            Format::Matroska => "Matroska (MKV)",
            Format::Avi => "AVI",
            Format::Mpeg => "MPEG",
        }
    }

    /// The kind a stated `mimetype` names, if it is one of these.
    pub fn of(mime: &str) -> Option<Format> {
        let mut parts = mime.split(';');
        let essence = parts.next()?.trim().to_ascii_lowercase();
        let codecs = parts.find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("codecs")
                .then(|| value.trim().trim_matches('"').trim().to_ascii_lowercase())
        });
        let is_hevc = codecs.as_deref().is_some_and(|list| {
            list.split(',').any(|token| {
                let head = token.trim().split('.').next().unwrap_or("");
                matches!(head, "hvc1" | "hev1" | "hevc" | "h265")
                    || token.trim().eq_ignore_ascii_case("h.265")
            })
        });
        Some(match essence.as_str() {
            "video/mp4" | "video/x-mp4" | "video/x-m4v" | "video/m4v" => {
                if is_hevc {
                    Format::Mp4Hevc
                } else {
                    Format::Mp4
                }
            }
            "video/webm" => Format::Webm,
            "video/ogg" | "video/x-ogg" | "application/ogg" => Format::Ogg,
            "video/quicktime" | "video/x-quicktime" => Format::QuickTime,
            "video/x-matroska" | "video/matroska" => Format::Matroska,
            "video/x-msvideo" | "video/avi" | "video/msvideo" | "video/vnd.avi" => Format::Avi,
            "video/mpeg" | "video/mpg" | "video/x-mpeg" => Format::Mpeg,
            _ => return None,
        })
    }

    /// The kind the first bytes of a file show, if they show an unambiguous container.
    pub fn sniff(bytes: &[u8]) -> Option<Format> {
        let at =
            |offset: usize, magic: &[u8]| bytes.get(offset..offset + magic.len()) == Some(magic);
        if at(4, b"ftyp") {
            return if at(8, b"qt  ") {
                Some(Format::QuickTime)
            } else {
                Some(Format::Mp4)
            };
        }
        if at(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
            let head = &bytes[..bytes.len().min(64)];
            let has = |magic: &[u8]| head.windows(magic.len()).any(|w| w == magic);
            return if has(b"webm") {
                Some(Format::Webm)
            } else if has(b"matroska") {
                Some(Format::Matroska)
            } else {
                None
            };
        }
        if at(0, b"OggS") {
            return Some(Format::Ogg);
        }
        if at(0, b"RIFF") && at(8, b"AVI ") {
            return Some(Format::Avi);
        }
        None
    }

    /// Returns the fixed static `Blob` MIME type to try when `supported` can play `self`,
    /// or `None` if `self` should be refused up front.
    ///
    /// Chrome and Firefox answer `""` to `canPlayType("video/quicktime")` (and often
    /// `"video/x-matroska"`) even though they play H.264/AAC `.mov` clips (labelled
    /// `video/mp4`) and many `.mkv` clips (labelled `video/webm`). Falling back to the
    /// compatible container MIME lets real iPhone/bridge `.mov` and `.mkv` clips play while
    /// runtime `<video>` error and `0×0` checks catch unsupported tracks.
    pub fn playback_mime(self, supported: Formats) -> Option<&'static str> {
        if supported.can(self) {
            return Some(self.blob_type());
        }
        match self {
            Format::QuickTime if supported.can(Format::Mp4) => Some("video/mp4"),
            Format::Matroska if supported.can(Format::Webm) => Some("video/webm"),
            Format::Mp4
            | Format::Mp4Hevc
            | Format::Webm
            | Format::Ogg
            | Format::QuickTime
            | Format::Matroska
            | Format::Avi
            | Format::Mpeg => None,
        }
    }

    /// Combines sniffed container bytes with the sender's stated format.
    ///
    /// Sniffed bytes override the stated container, except an explicit `Mp4Hevc` codec
    /// label is preserved when the bytes sniff as MP4 so HEVC is not downgraded to plain
    /// container probing.
    pub fn resolve(stated: Option<Format>, bytes: &[u8]) -> Option<Format> {
        match (Self::sniff(bytes), stated) {
            (Some(Format::Mp4), Some(Format::Mp4Hevc)) => Some(Format::Mp4Hevc),
            (Some(sniffed), _) => Some(sniffed),
            (None, stated) => stated,
        }
    }
}

/// The video kinds a browser said it can play (anything other than `""` from `canPlayType`).
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct Formats(u8);

impl Formats {
    /// Every kind: what tests start with.
    pub const ALL: Formats = Formats(u8::MAX);

    /// With `format` playable or not.
    pub fn with(self, format: Format, playable: bool) -> Self {
        let bit = 1u8 << (format as u8);
        Formats(if playable {
            self.0 | bit
        } else {
            self.0 & !bit
        })
    }

    pub fn can(self, format: Format) -> bool {
        self.0 & (1u8 << (format as u8)) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl fmt::Debug for Formats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(Format::ALL.into_iter().filter(|format| self.can(*format)))
            .finish()
    }
}

/// Why a video download ended without bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchError {
    /// Actual file size exceeded the active `max_bytes` limit.
    TooLarge,
    /// Actual file size exceeded what the sender declared in `info.size`.
    LargerThanDeclared,
    /// Network failure, decryption error, or missing local send-queue entry.
    Failed,
    /// Download hit the worker timeout.
    TimedOut,
    /// Shared browser download budget stayed busy past the wait bound (`R3-1`).
    Busy,
}

/// What the browser's `<video>` overlay reports back to the engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// At least one video frame decoded with non-zero dimensions (`videoWidth > 0 && videoHeight > 0`).
    Ready,
    /// Media error, rejected `play()` (other than autoplay/abort), or audio-only `0×0` decode.
    Unsupported,
    /// Autoplay was blocked (`NotAllowedError`); keep native controls visible so the user can tap Play.
    Refused,
    /// Closed from the overlay DOM (close button or backdrop tap).
    Closed,
}

/// A tagged update from the browser's `<video>` element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Update {
    pub id: u64,
    pub event: Event,
}

/// Visual state of the browser's video overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Downloading, decrypting, or waiting for the first decoded video frame.
    Loading,
    /// Playing or ready with native controls visible.
    Playing,
    /// Autoplay refused (`NotAllowedError`): `<video controls>` visible with a tap prompt.
    TapToPlay,
    /// Refused or failed: `<video>` hidden and unloaded, message + "Download original" shown.
    Failed,
}

/// Snapshot of the open video overlay for the browser shell to mirror into the DOM.
#[derive(Clone, PartialEq, Eq)]
pub struct Overlay {
    pub id: u64,
    pub phase: Phase,
    /// Sanitized attachment name displayed in the overlay header.
    pub title: String,
    /// Status or failure explanation shown inside the overlay card.
    pub message: Option<String>,
    /// Whether the "Download original" control is offered.
    pub can_download: bool,
    /// Current app toast mirrored into the overlay footer while saving/downloading.
    pub notice: Option<String>,
}

/// Hand-written: file names and messages stay out of logs.
impl fmt::Debug for Overlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoOverlay")
            .field("id", &self.id)
            .field("phase", &self.phase)
            .field("has_title", &!self.title.is_empty())
            .field("has_message", &self.message.is_some())
            .field("can_download", &self.can_download)
            .field("has_notice", &self.notice.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_caps_match_phone_and_desktop_rules() {
        assert_eq!(PHONE_MAX_FILE, 100_000_000);
        assert_eq!(DESKTOP_MAX_FILE, 250_000_000);
        assert_eq!(max_file(true), PHONE_MAX_FILE);
        assert_eq!(max_file(false), DESKTOP_MAX_FILE);
    }

    #[test]
    fn stated_mime_maps_formats_and_detects_hevc() {
        for (mime, expected) in [
            ("video/mp4", Some(Format::Mp4)),
            (
                "VIDEO/MP4; codecs=\"avc1.42E01E, mp4a.40.2\"",
                Some(Format::Mp4),
            ),
            ("video/x-m4v", Some(Format::Mp4)),
            (
                "video/mp4; codecs=\"hvc1.1.6.L93.B0, mp4a.40.2\"",
                Some(Format::Mp4Hevc),
            ),
            ("video/mp4; codecs=hev1.1.6.L93.B0", Some(Format::Mp4Hevc)),
            (
                "video/mp4 ; Codecs = \" mp4a.40.2, hevc \"",
                Some(Format::Mp4Hevc),
            ),
            ("video/mp4; codecs=h.265", Some(Format::Mp4Hevc)),
            ("video/webm", Some(Format::Webm)),
            ("video/webm; codecs=vp8,opus", Some(Format::Webm)),
            ("video/ogg", Some(Format::Ogg)),
            ("application/ogg", Some(Format::Ogg)),
            ("video/quicktime", Some(Format::QuickTime)),
            ("video/x-matroska", Some(Format::Matroska)),
            ("video/matroska", Some(Format::Matroska)),
            ("video/x-msvideo", Some(Format::Avi)),
            ("video/avi", Some(Format::Avi)),
            ("video/mpeg", Some(Format::Mpeg)),
            ("video/3gpp", None),
            ("audio/mp4", None),
            ("text/html", None),
            ("", None),
        ] {
            assert_eq!(Format::of(mime), expected, "{mime}");
        }
    }

    #[test]
    fn sniff_identifies_containers_and_resolve_keeps_hevc_hint() {
        assert_eq!(Format::sniff(b"\0\0\0\x18ftypisom\0\0"), Some(Format::Mp4));
        assert_eq!(
            Format::sniff(b"\0\0\0\x14ftypqt  \0\0"),
            Some(Format::QuickTime)
        );
        assert_eq!(
            Format::sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01\x42\x82\x84webm"),
            Some(Format::Webm)
        );
        assert_eq!(
            Format::sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x88matroska"),
            Some(Format::Matroska)
        );
        assert_eq!(
            Format::sniff(b"\x1a\x45\xdf\xa3\x9f\x42\x82\x85other"),
            None
        );
        assert_eq!(Format::sniff(b"OggS\0\x02"), Some(Format::Ogg));
        assert_eq!(Format::sniff(b"RIFF\0\0\0\0AVI LIST"), Some(Format::Avi));
        assert_eq!(Format::sniff(b"RIFF\0\0\0\0WAVEfmt "), None);
        assert_eq!(Format::sniff(b"not a video"), None);

        // Sniffed MP4 keeps explicit stated HEVC codec parameter.
        assert_eq!(
            Format::resolve(Some(Format::Mp4Hevc), b"\0\0\0\x18ftypisom"),
            Some(Format::Mp4Hevc)
        );
        // Sniffed container overrides lying stated MIME.
        assert_eq!(
            Format::resolve(Some(Format::Mp4), b"RIFF\0\0\0\0AVI "),
            Some(Format::Avi)
        );
        // Unknown bytes fall back to stated format.
        assert_eq!(
            Format::resolve(Some(Format::Mpeg), b"opaque bytes"),
            Some(Format::Mpeg)
        );
        // Fixed static blob MIME for HEVC is still `video/mp4`.
        assert_eq!(Format::Mp4Hevc.blob_type(), "video/mp4");
    }

    #[test]
    fn formats_bitset_and_redacted_overlay_debug() {
        let formats = Formats::default()
            .with(Format::Mp4, true)
            .with(Format::Webm, true)
            .with(Format::Mp4, false);
        assert!(!formats.can(Format::Mp4));
        assert!(formats.can(Format::Webm));
        assert!(!formats.can(Format::Avi));
        assert_eq!(format!("{formats:?}"), "[Webm]");

        let overlay = Overlay {
            id: 7,
            phase: Phase::Failed,
            title: "secret-birthday.mov".to_owned(),
            message: Some("Cannot play secret-birthday.mov".to_owned()),
            can_download: true,
            notice: Some("Saving secret-birthday.mov".to_owned()),
        };
        let dbg = format!("{overlay:?}");
        assert!(!dbg.contains("secret-birthday"), "{dbg}");
        assert!(dbg.contains("id: 7"), "{dbg}");
        assert!(dbg.contains("phase: Failed"), "{dbg}");
    }

    #[test]
    fn quicktime_and_matroska_fall_back_to_mp4_and_webm_when_unprobed() {
        let chrome_like = Formats::default()
            .with(Format::Mp4, true)
            .with(Format::Webm, true);
        assert_eq!(
            Format::QuickTime.playback_mime(chrome_like),
            Some("video/mp4")
        );
        assert_eq!(
            Format::Matroska.playback_mime(chrome_like),
            Some("video/webm")
        );
        assert_eq!(Format::Avi.playback_mime(chrome_like), None);
        assert_eq!(Format::Mp4Hevc.playback_mime(chrome_like), None);

        // Safari-like: direct QuickTime support keeps `video/quicktime`.
        let safari_like = chrome_like.with(Format::QuickTime, true);
        assert_eq!(
            Format::QuickTime.playback_mime(safari_like),
            Some("video/quicktime")
        );

        // No MP4 or WebM support: QuickTime and Matroska are refused up front.
        let none = Formats::default();
        assert_eq!(Format::QuickTime.playback_mime(none), None);
        assert_eq!(Format::Matroska.playback_mime(none), None);
    }
}
