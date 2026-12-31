//! The sounds and videos to play, and the sounds to write down as text: one of each kind at a
//! time (of the last, several), given up when the app cancels it.

use std::path::PathBuf;
use std::time::Duration;

use matrix_sdk::Client;

use super::budget::{BUSY_DOWNLOAD, NotHad, whole_file};
use super::http::Refused;
use super::source::{Wanted, get_outside, get_with_cache_hint};
use super::{IDLE, Media};
use crate::audio::{self, Fetched, TempAudio};
use crate::files::{self, Content};
use crate::images::{human_size_down, human_size_up};
use crate::locks::lock_or_recover;
use crate::matrix::MatrixEvent;
use crate::matrix::answer::answer;
use crate::model::Attachment;
use crate::rt;

/// A sound to play is waited for; a large one may take a while.
const AUDIO_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Said instead of playing nothing, for a file that came without content and whose sender does not
/// say that it has any: it may be empty, or the server answered with nothing.
const EMPTY: &str = "the file is empty";

/// A video played in the browser may be up to 250 MB on desktop.
const VIDEO_TIMEOUT: Duration = Duration::from_secs(15 * 60);

impl Media {
    /// Downloads a voice or audio message (decrypting it if needed, at most
    /// [`audio::MAX_FILE`] bytes) into a private file in `dir` (or, without `dir`, into
    /// memory: the browser's), in place of one that is still on its way. The outcome
    /// arrives as [`MatrixEvent::AudioFetched`]; a download given up is not answered (its
    /// file, if it got that far, is removed).
    pub fn fetch_audio(&self, id: u64, file: Attachment, dir: Option<PathBuf>) {
        let client = self.client.clone();
        let inflight_budget = self.inflight_budget.clone();
        let work = async move {
            if let Some(dir) = dir {
                return load_audio(&client, &file, dir).await.map(Fetched::File);
            }
            small_enough_to_play(file.size)?;
            let wanted = Wanted::File(file.size);
            let download =
                |limit| get_with_cache_hint(&client, &file.source, None, limit, wanted, true);
            let (budget, cap) = (inflight_budget.as_ref(), audio::MAX_FILE);
            let got = whole_file(budget, file.size, cap, true, AUDIO_TIMEOUT, download).await;
            let bytes = got.map_err(not_played)?;
            if bytes.is_empty() {
                return Err(EMPTY.to_owned());
            }
            Ok(Fetched::Bytes(bytes))
        };
        let mut audio = lock_or_recover(&self.audio);
        audio.abort_all();
        while audio.try_join_next().is_some() {}
        audio.spawn(answer(
            "media::audio",
            self.events.clone(),
            move |result| MatrixEvent::AudioFetched { id, result },
            Err("the download failed".to_owned()),
            work,
        ));
    }

    /// Gives up the download of the sound to play, if one is on its way.
    pub fn cancel_audio(&self) {
        lock_or_recover(&self.audio).abort_all();
    }

    /// Downloads and decrypts a video for browser playback (at most `max_bytes`; it waits
    /// outside the app's memory, [`get_outside`]), replacing any earlier in-flight video
    /// download. Skips writing back into the SDK media store so large videos are not
    /// cloned or stored in IndexedDB.
    pub fn fetch_video(&self, id: u64, file: Attachment, max_bytes: u64) {
        use crate::video::FetchError;
        let client = self.client.clone();
        let inflight_budget = self.inflight_budget.clone();
        let work = async move {
            // It is not kept in the SDK's store: that would be another copy.
            let (source, size, first) = (&file.source, file.size, files::CONTENT_HEAD);
            let download = |limit| get_outside(&client, source, size, limit, IDLE, first);
            let budget = inflight_budget.as_ref();
            let got =
                whole_file(budget, file.size, max_bytes, false, VIDEO_TIMEOUT, download).await;
            let video = got.map_err(FetchError::from)?;
            if video.size() == 0 {
                return Err(FetchError::Empty);
            }
            Ok(Content::from(video))
        };
        let mut video = lock_or_recover(&self.video);
        video.abort_all();
        while video.try_join_next().is_some() {}
        video.spawn(answer(
            "media::video",
            self.events.clone(),
            move |result| MatrixEvent::VideoFetched { id, result },
            Err(FetchError::Failed),
            work,
        ));
    }

    /// Gives up the download of the video to play, if one is on its way.
    pub fn cancel_video(&self) {
        lock_or_recover(&self.video).abort_all();
    }
}

impl From<NotHad> for crate::video::FetchError {
    fn from(not: NotHad) -> Self {
        match not {
            NotHad::TookTooLong => Self::TimedOut,
            NotHad::Refused(refused) => match refused {
                Refused::LargerThanDeclared { .. } => Self::LargerThanDeclared,
                Refused::TooLarge(_) => Self::TooLarge,
                Refused::Busy => Self::Busy,
                Refused::Failed => Self::Failed,
            },
        }
    }
}

impl Media {
    /// As [`Media::fetch_audio`], for a sound that is to be transcribed: beside what is
    /// fetched to be played, and beside others of its kind. The outcome arrives as
    /// [`MatrixEvent::SpeechFetched`]; a download given up is not answered.
    pub fn fetch_speech(&self, id: u64, file: Attachment, dir: PathBuf) {
        let client = self.client.clone();
        let work = async move { load_audio(&client, &file, dir).await };
        let mut speech = lock_or_recover(&self.speech);
        let (tasks, handles) = &mut *speech;
        while tasks.try_join_next().is_some() {}
        handles.retain(|_, handle| !handle.is_finished());
        let handle = tasks.spawn(answer(
            "media::speech",
            self.events.clone(),
            move |result| MatrixEvent::SpeechFetched { id, result },
            Err("the download failed".to_owned()),
            work,
        ));
        handles.insert(id, handle);
    }

    /// Gives up the download of the sound to transcribe with this number, if it is on
    /// its way.
    pub fn cancel_speech(&self, id: u64) {
        let mut speech = lock_or_recover(&self.speech);
        if let Some(handle) = speech.1.remove(&id) {
            handle.abort();
        }
    }
}

/// Whether a sound of `declared` bytes, as its sender says, may be played: saves a request when
/// the sender is honest about a large file.
fn small_enough_to_play(declared: Option<u64>) -> Result<(), String> {
    match declared.filter(|size| *size > audio::MAX_FILE) {
        // Rounded up: over the limit, never read as it.
        Some(size) => Err(format!("too large to play here ({})", human_size_up(size))),
        None => Ok(()),
    }
}

/// Why a sound cannot be played.
fn not_played(not: NotHad) -> String {
    match not {
        NotHad::TookTooLong => "the download took too long".to_owned(),
        NotHad::Refused(refused) => match refused {
            Refused::LargerThanDeclared {
                actual: Some(size), ..
            } => format!("larger than its sender declared ({})", human_size_up(size)),
            Refused::LargerThanDeclared { actual: None, .. } => {
                "larger than its sender declared".to_owned()
            }
            Refused::TooLarge(_) => format!(
                "too large to play here (over {})",
                human_size_down(audio::MAX_FILE)
            ),
            Refused::Busy => format!("{BUSY_DOWNLOAD} to finish"),
            Refused::Failed => "the download failed".to_owned(),
        },
    }
}

/// The file of a voice or audio message (decrypted, at most [`audio::MAX_FILE`] bytes), in a
/// private file of its own in `dir`.
async fn load_audio(client: &Client, file: &Attachment, dir: PathBuf) -> Result<TempAudio, String> {
    let loading = async {
        small_enough_to_play(file.size)?;
        let (source, cap) = (&file.source, audio::MAX_FILE);
        let wanted = Wanted::File(file.size);
        let bytes = get_with_cache_hint(client, source, None, cap, wanted, true).await;
        let bytes = bytes.map_err(|refused| not_played(NotHad::Refused(refused)))?;
        if bytes.is_empty() {
            return Err(EMPTY.to_owned());
        }
        let mime = file.audio.as_ref().and_then(|meta| meta.mime.clone());
        #[cfg(not(target_family = "wasm"))]
        let created =
            tokio::task::spawn_blocking(move || TempAudio::create(&dir, mime.as_deref(), &bytes))
                .await;
        // The browser has the page's thread only: the work is done in place.
        #[cfg(target_family = "wasm")]
        let created = Ok::<_, rt::JoinError>(TempAudio::create(&dir, mime.as_deref(), &bytes));
        created
            .map_err(|_| "it could not be put into a file".to_owned())?
            .map_err(|err| {
                tracing::debug!(why = %crate::logsafe::kind(&err), "could not write a sound to play");
                "it could not be put into a file".to_owned()
            })
    };
    let loaded = rt::timeout(AUDIO_TIMEOUT, loading).await;
    loaded.unwrap_or_else(|_| Err(not_played(NotHad::TookTooLong)))
}

#[cfg(test)]
mod tests;
