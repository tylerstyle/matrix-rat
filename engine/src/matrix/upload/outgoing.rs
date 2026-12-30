//! A file as the app hands it over for sending ([`OutgoingFile`]): where it is read from, and for a
//! recording what makes a voice message of it ([`VoiceMeta`]).
//!
//! The file of a recording has a name of this app's making, which would mean nothing to the user.
//! What it is called instead stands here too ([`told_of`]).

use std::path::PathBuf;
use std::time::Duration;

use crate::files::Source;
use crate::upload;

/// What a voice message is called where the user reads about it: the file is one of
/// this app's own, and its name would mean nothing.
pub(super) const VOICE_TOLD: &str = "The voice message";
pub(super) const VOICE_TOLD_WITHIN: &str = "the voice message";
/// How many values stand in for a waveform that was not given.
const FLAT_WAVEFORM: usize = 16;

/// What makes a file a voice message (MSC3245): how long the recording is and how
/// loud it is along the way.
#[derive(Clone, PartialEq, Eq)]
pub struct VoiceMeta {
    pub duration: Duration,
    /// Loudness along the sound, each value from 0 to 1024. Louder values are cut to
    /// that, and of more than [`crate::audio::MAX_WAVEFORM`] the loudest of each
    /// stretch is sent.
    pub waveform: Vec<u16>,
}

/// Hand-written: only the shape, as for a received one (`AudioMeta`).
impl std::fmt::Debug for VoiceMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VoiceMeta")
            .field("duration", &self.duration)
            .field("waveform", &self.waveform.len())
            .finish()
    }
}

impl VoiceMeta {
    /// The waveform as the SDK takes it: values from 0 to 1, bounded in number, and
    /// never empty. The SDK leaves the whole block about the sound out of the event
    /// when there is no waveform, and other clients then show no voice message.
    pub(super) fn levels(&self) -> Vec<f32> {
        let values: Vec<u64> = self.waveform.iter().copied().map(u64::from).collect();
        let bounded = crate::audio::bounded_waveform(&values);
        if bounded.is_empty() {
            return vec![0.0; FLAT_WAVEFORM];
        }
        bounded
            .into_iter()
            .map(|value| f32::from(value) / f32::from(crate::audio::MAX_AMPLITUDE))
            .collect()
    }
}

/// A file to send, with what makes it a voice message if it is one. One thing, so
/// that the details of a recording can never end up with another file.
#[derive(Clone)]
pub struct OutgoingFile {
    /// A path (the terminal), or bytes in memory (the browser).
    pub source: Source,
    pub voice: Option<VoiceMeta>,
}

/// Hand-written: a path or a name can say a lot about the user; bytes as a length only.
impl std::fmt::Debug for OutgoingFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let voice = self.voice.is_some();
        match &self.source {
            Source::Path(_) if voice => f.write_str("OutgoingFile(voice)"),
            Source::Path(_) => f.write_str("OutgoingFile"),
            Source::Bytes { data, .. } if voice => {
                write!(f, "OutgoingFile({} bytes, voice)", data.len())
            }
            Source::Bytes { data, .. } => write!(f, "OutgoingFile({} bytes)", data.len()),
            Source::Picked(file) => write!(f, "OutgoingFile({} bytes)", file.size()),
        }
    }
}

impl From<Source> for OutgoingFile {
    fn from(source: Source) -> Self {
        Self {
            source,
            voice: None,
        }
    }
}

impl From<PathBuf> for OutgoingFile {
    fn from(path: PathBuf) -> Self {
        Source::Path(path).into()
    }
}

/// For tests that only ask which files were sent.
#[cfg(test)]
impl PartialEq<PathBuf> for OutgoingFile {
    fn eq(&self, path: &PathBuf) -> bool {
        self.source.path() == Some(path.as_path())
    }
}

/// The name of `file` for the user. A recording's file has one of this app's making, and is
/// called `voice`.
pub(super) fn told_of(file: &OutgoingFile, voice: &str) -> String {
    match file.voice {
        Some(_) => voice.to_owned(),
        None => upload::told_name_of(&file.source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_details_print_only_their_shape() {
        let voice = VoiceMeta {
            duration: Duration::from_secs(12),
            waveform: vec![4, 4, 4],
        };
        assert_eq!(
            format!("{voice:?}"),
            "VoiceMeta { duration: 12s, waveform: 3 }"
        );
    }
}
