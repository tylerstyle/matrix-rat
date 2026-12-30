//! In the browser the page plays the sound: what is asked of it (`OsRequest`), and what it must
//! be told when a sound does not come.

use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::unbounded_channel;

use super::sound::{Phase, Playing};
use crate::app::{App, OsRequest};
use crate::audio::{Format, Formats, Reported};
use crate::time::Instant;

/// What the toast says of a kind of file the browser cannot play.
pub(super) fn cannot_play(format: Format) -> String {
    format!(
        "This browser can't play {}; use Download original",
        format.name()
    )
}

impl App {
    /// The browser's page plays sounds itself (its audio element), the kinds in
    /// `formats` (what its `canPlayType` said). Once, at the page's start.
    pub fn set_audio_formats(&mut self, formats: Formats) {
        self.audio.browser = Some(formats);
    }

    /// What was sent on the browser's sound's control channel goes to the page, in
    /// order; the channel of a sound that is gone is let go. Before each request about a
    /// sound, so that one sound's last word comes before the next one's first.
    pub(in crate::app) fn drain_audio_controls(&mut self) {
        let Some((id, receiver)) = &mut self.audio.browser_control else {
            return;
        };
        let id = *id;
        let gone = loop {
            match receiver.try_recv() {
                Ok(control) => self
                    .os_requests
                    .push(OsRequest::AudioControl { id, control }),
                Err(TryRecvError::Empty) => break false,
                Err(TryRecvError::Disconnected) => break true,
            }
        };
        if gone {
            self.audio.browser_control = None;
        }
    }

    /// In the browser: the sound its element was readied for (`OsRequest::UnlockAudio`)
    /// will not come, so it lets its silent clip and the lock screen's words go. Each way
    /// a loading sound ends without `OsRequest::PlayAudio` comes here; the terminal has
    /// nothing to let go.
    pub(in crate::app) fn release_browser_audio(&mut self) {
        if self.audio.browser.is_some() {
            // An earlier sound's last word first.
            self.drain_audio_controls();
            self.os_requests.push(OsRequest::ReleaseAudio);
        }
    }

    /// The bytes of sound `id` arrived: the page plays them, unless they show a kind it
    /// cannot play (the bytes are believed over the sender's word).
    pub(super) fn play_in_browser(&mut self, id: u64, bytes: Vec<u8>) {
        let (Some(formats), Some(sound)) = (self.audio.browser, self.audio.current.as_mut()) else {
            self.audio.current = None;
            self.release_browser_audio();
            return;
        };
        let format = Format::sniff(&bytes).or(sound.stated);
        if let Some(format) = format.filter(|format| !formats.can(*format)) {
            self.audio.current = None;
            self.release_browser_audio();
            self.show_toast(cannot_play(format));
            return;
        }
        let voice = sound.voice;
        let speed = self.audio.speed;
        let (control, receiver) = unbounded_channel();
        sound.phase = Phase::Playing(Playing {
            control,
            started: Instant::now(),
            started_speed: speed,
            controllable: false,
            reported: Reported::default(),
        });
        // An earlier sound's last word first; then this one's channel is listened to.
        self.drain_audio_controls();
        self.audio.browser_control = Some((id, receiver));
        self.os_requests.push(OsRequest::PlayAudio {
            id,
            bytes,
            mime: format.map_or("", Format::blob_type),
            voice,
            speed,
        });
    }
}

#[cfg(test)]
mod tests;
