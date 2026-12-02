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
    /// Ogg without a codec is taken for Opus: Matrix's voice messages are.
    pub fn of(mime: &str) -> Option<Format> {
        let mut parts = mime.split(';');
        let essence = parts.next()?.trim().to_ascii_lowercase();
        let vorbis = parts.any(|part| {
            let part = part.trim().to_ascii_lowercase();
            part.strip_prefix("codecs=")
                .is_some_and(|codecs| codecs.contains("vorbis"))
        });
        Some(match essence.as_str() {
            "audio/ogg" | "audio/x-ogg" | "application/ogg" | "audio/vorbis" if vorbis => {
                Format::OggVorbis
            }
            "audio/vorbis" => Format::OggVorbis,
            "audio/ogg" | "audio/x-ogg" | "application/ogg" | "audio/opus" => Format::OggOpus,
            "audio/webm" => Format::WebmOpus,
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
            // The first page holds the stream's head: Opus says so in its first packet.
            let head = &bytes[..bytes.len().min(128)];
            let opus = head.windows(8).any(|window| window == b"OpusHead");
            return Some(if opus {
                Format::OggOpus
            } else {
                Format::OggVorbis
            });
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
            // A frame's sync word: layer bits 00 are AAC's (ADTS), others MPEG audio's.
            [0xff, second, ..] if second & 0xf0 == 0xf0 && second & 0x06 == 0 => Some(Format::Aac),
            [0xff, second, ..] if second & 0xe0 == 0xe0 => Some(Format::Mp3),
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
            ("audio/opus", Some(Format::OggOpus)),
            ("audio/webm", Some(Format::WebmOpus)),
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
        assert_eq!(Format::sniff(b"fLaC\0\0"), Some(Format::Flac));
        assert_eq!(Format::sniff(b"RIFF\0\0\0\0WAVEfmt "), Some(Format::Wav));
        assert_eq!(
            Format::sniff(&[0x1a, 0x45, 0xdf, 0xa3, 1]),
            Some(Format::WebmOpus)
        );
        assert_eq!(Format::sniff(b"\0\0\0\x20ftypM4A "), Some(Format::Mp4Aac));
        assert_eq!(Format::sniff(b"ID3\x04"), Some(Format::Mp3));
        assert_eq!(Format::sniff(&[0xff, 0xfb, 0x90]), Some(Format::Mp3));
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
