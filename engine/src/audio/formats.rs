//! What a browser plays: the kinds of sound files its audio element is asked about
//! (`canPlayType`, once at the page's start), how a sound's kind is told from its stated
//! type or, failing that, from its first bytes, and the type its `Blob` gets.
//!
//! The terminal hands any file to its player and learns of a failure at the end; the
//! browser says beforehand what it cannot play (an iPhone before iOS 18.4 plays no
//! Ogg/Opus, which is what Element's voice messages are), so such a sound is not even
//! fetched and the user is told why.

use std::fmt;

/// A kind of sound file the browser is asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Element's voice messages (and most of Matrix's).
    OggOpus,
    OggVorbis,
    WebmOpus,
    /// AAC in MP4 (`.m4a`): what iPhones record.
    Mp4Aac,
    /// AAC on its own (ADTS).
    Aac,
    Mp3,
    Wav,
    Flac,
}

impl Format {
    pub const ALL: [Format; 8] = [
        Format::OggOpus,
        Format::OggVorbis,
        Format::WebmOpus,
        Format::Mp4Aac,
        Format::Aac,
        Format::Mp3,
        Format::Wav,
        Format::Flac,
    ];

    /// What the browser is asked (`canPlayType`): with the codec where the container
    /// alone says too little.
    pub fn probe(self) -> &'static str {
        match self {
            Format::OggOpus => "audio/ogg; codecs=opus",
            Format::OggVorbis => "audio/ogg; codecs=vorbis",
            Format::WebmOpus => "audio/webm; codecs=opus",
            Format::Mp4Aac => "audio/mp4; codecs=\"mp4a.40.2\"",
            Format::Aac => "audio/aac",
            Format::Mp3 => "audio/mpeg",
            Format::Wav => "audio/wav",
            Format::Flac => "audio/flac",
        }
    }

    /// The type of the sound's `Blob`: the container's, from a fixed list (never the
    /// sender's words).
    pub fn blob_type(self) -> &'static str {
        match self {
            Format::OggOpus | Format::OggVorbis => "audio/ogg",
            Format::WebmOpus => "audio/webm",
            Format::Mp4Aac => "audio/mp4",
            Format::Aac => "audio/aac",
            Format::Mp3 => "audio/mpeg",
            Format::Wav => "audio/wav",
            Format::Flac => "audio/flac",
        }
    }

    /// Its name, for the user.
    pub fn name(self) -> &'static str {
        match self {
            Format::OggOpus => "Ogg/Opus",
            Format::OggVorbis => "Ogg/Vorbis",
            Format::WebmOpus => "WebM/Opus",
            Format::Mp4Aac | Format::Aac => "AAC",
            Format::Mp3 => "MP3",
            Format::Wav => "WAV",
            Format::Flac => "FLAC",
        }
    }

    /// The kind a stated type (a message's `mimetype`) names, if it is one of these.
    /// Ogg and WebM without a codec are taken for Opus: Matrix's voice messages are. With
    /// a codec none of these has (WebM/Vorbis, Ogg/FLAC), it is none of them.
    pub fn of(mime: &str) -> Option<Format> {
        let mut parts = mime.split(';');
        let essence = parts.next()?.trim().to_ascii_lowercase();
        // `codecs=opus`, also written `codecs = "opus"`.
        let codecs = parts.find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("codecs")
                .then(|| value.trim().trim_matches('"').trim().to_ascii_lowercase())
        });
        let codec = |name: &str| codecs.as_deref().is_none_or(|codecs| codecs.contains(name));
        Some(match essence.as_str() {
            "audio/vorbis" => Format::OggVorbis,
            "audio/opus" => Format::OggOpus,
            "audio/ogg" | "audio/x-ogg" | "application/ogg" => {
                if codecs
                    .as_deref()
                    .is_some_and(|codecs| codecs.contains("vorbis"))
                {
                    Format::OggVorbis
                } else if codec("opus") {
                    Format::OggOpus
                } else {
                    return None;
                }
            }
            "audio/webm" if codec("opus") => Format::WebmOpus,
            "audio/webm" => return None,
            "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Format::Mp4Aac,
            "audio/aac" | "audio/x-aac" | "audio/aacp" => Format::Aac,
            "audio/mpeg" | "audio/mp3" | "audio/x-mp3" | "audio/mpeg3" => Format::Mp3,
            "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => Format::Wav,
            "audio/flac" | "audio/x-flac" => Format::Flac,
            _ => return None,
        })
    }

    /// The kind the first bytes of a file show, if they show one of these.
    pub fn sniff(bytes: &[u8]) -> Option<Format> {
        let at =
            |offset: usize, magic: &[u8]| bytes.get(offset..offset + magic.len()) == Some(magic);
        if at(0, b"OggS") {
            // The first page holds the stream's head, which names its codec in its first
            // packet. Another codec in Ogg (FLAC, Speex) is none of these: the browser
            // looks itself.
            let head = &bytes[..bytes.len().min(128)];
            let has = |magic: &[u8]| head.windows(magic.len()).any(|window| window == magic);
            return if has(b"OpusHead") {
                Some(Format::OggOpus)
            } else if has(b"\x01vorbis") {
                Some(Format::OggVorbis)
            } else {
                None
            };
        }
        if at(0, b"fLaC") {
            return Some(Format::Flac);
        }
        if at(0, b"RIFF") && at(8, b"WAVE") {
            return Some(Format::Wav);
        }
        if at(0, &[0x1a, 0x45, 0xdf, 0xa3]) {
            return Some(Format::WebmOpus);
        }
        if at(4, b"ftyp") {
            return Some(Format::Mp4Aac);
        }
        if at(0, b"ID3") {
            return Some(Format::Mp3);
        }
        match bytes {
            // A frame's sync word: layer bits 00 are AAC's (ADTS), others MPEG audio's,
            // where version bits 01 and layer bits 00 are reserved (no MPEG audio frame).
            [0xff, second, ..] if second & 0xf0 == 0xf0 && second & 0x06 == 0 => Some(Format::Aac),
            [0xff, second, ..]
                if second & 0xe0 == 0xe0 && second & 0x18 != 0x08 && second & 0x06 != 0 =>
            {
                Some(Format::Mp3)
            }
            _ => None,
        }
    }
}

/// The kinds a browser said it plays (anything but `""` from `canPlayType`).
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
}

impl fmt::Debug for Formats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(Format::ALL.into_iter().filter(|format| self.can(*format)))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stated_type_names_its_kind_and_ogg_is_taken_for_opus() {
        for (mime, format) in [
            ("audio/ogg", Some(Format::OggOpus)),
            ("AUDIO/OGG; codecs=opus", Some(Format::OggOpus)),
            ("audio/ogg; codecs=vorbis", Some(Format::OggVorbis)),
            ("audio/ogg; codecs=\"vorbis\"", Some(Format::OggVorbis)),
            ("audio/ogg; codecs = vorbis", Some(Format::OggVorbis)),
            ("audio/ogg ; Codecs = \" vorbis \"", Some(Format::OggVorbis)),
            ("audio/ogg; codecs = \"opus\"", Some(Format::OggOpus)),
            ("audio/ogg; codecs=flac", None),
            ("audio/ogg; rate=48000", Some(Format::OggOpus)),
            ("audio/opus", Some(Format::OggOpus)),
            ("audio/webm", Some(Format::WebmOpus)),
            ("audio/webm; codecs=opus", Some(Format::WebmOpus)),
            ("audio/webm; codecs = \"opus\"", Some(Format::WebmOpus)),
            ("audio/webm; codecs=vorbis", None),
            ("audio/mp4", Some(Format::Mp4Aac)),
            ("audio/x-m4a", Some(Format::Mp4Aac)),
            ("audio/aac", Some(Format::Aac)),
            ("audio/mpeg", Some(Format::Mp3)),
            ("audio/x-wav", Some(Format::Wav)),
            ("audio/flac", Some(Format::Flac)),
            ("audio/amr", None),
            ("text/html", None),
            ("", None),
        ] {
            assert_eq!(Format::of(mime), format, "{mime}");
        }
    }

    #[test]
    fn the_first_bytes_show_the_kind() {
        let mut opus = b"OggS\0\x02".to_vec();
        opus.resize(28, 0);
        opus.extend_from_slice(b"OpusHead");
        assert_eq!(Format::sniff(&opus), Some(Format::OggOpus));
        assert_eq!(
            Format::sniff(b"OggS\0\x02\x01vorbis"),
            Some(Format::OggVorbis)
        );
        // Ogg with another codec: FLAC, Speex, or a head not seen.
        assert_eq!(Format::sniff(b"OggS\0\x02\x7fFLAC\x01\0"), None);
        assert_eq!(Format::sniff(b"OggS\0\x02Speex   1.2"), None);
        assert_eq!(Format::sniff(b"OggS\0\x02vorbis"), None);
        assert_eq!(Format::sniff(b"fLaC\0\0"), Some(Format::Flac));
        assert_eq!(Format::sniff(b"RIFF\0\0\0\0WAVEfmt "), Some(Format::Wav));
        assert_eq!(
            Format::sniff(&[0x1a, 0x45, 0xdf, 0xa3, 1]),
            Some(Format::WebmOpus)
        );
        assert_eq!(Format::sniff(b"\0\0\0\x20ftypM4A "), Some(Format::Mp4Aac));
        assert_eq!(Format::sniff(b"ID3\x04"), Some(Format::Mp3));
        assert_eq!(Format::sniff(&[0xff, 0xfb, 0x90]), Some(Format::Mp3));
        // MPEG-2 and 2.5, layer III.
        assert_eq!(Format::sniff(&[0xff, 0xf3, 0x90]), Some(Format::Mp3));
        assert_eq!(Format::sniff(&[0xff, 0xe3, 0x90]), Some(Format::Mp3));
        // The reserved version (01) and the reserved layer (00, not AAC's sync): none.
        assert_eq!(Format::sniff(&[0xff, 0xeb, 0x90]), None);
        assert_eq!(Format::sniff(&[0xff, 0xe9, 0x90]), None);
        assert_eq!(Format::sniff(&[0xff, 0xe1, 0x90]), None);
        assert_eq!(Format::sniff(&[0xff, 0xf1, 0x50]), Some(Format::Aac));
        assert_eq!(Format::sniff(b"<html>"), None);
        assert_eq!(Format::sniff(b""), None);
        assert_eq!(Format::sniff(b"Ogg"), None);
    }

    #[test]
    fn the_set_holds_what_the_browser_said() {
        let formats = Formats::default()
            .with(Format::Mp3, true)
            .with(Format::OggOpus, true)
            .with(Format::OggOpus, false);
        assert!(formats.can(Format::Mp3));
        assert!(!formats.can(Format::OggOpus));
        assert!(!formats.can(Format::Flac));
        assert_eq!(format!("{formats:?}"), "[Mp3]");
        assert!(
            Format::ALL
                .into_iter()
                .all(|format| Formats::ALL.can(format))
        );
        // Every kind has a question, a type and a name of its own kind.
        for format in Format::ALL {
            assert!(format.probe().starts_with(format.blob_type()), "{format:?}");
            assert_eq!(Format::of(format.probe()), Some(format), "{format:?}");
            assert!(!format.name().is_empty());
        }
    }
}
