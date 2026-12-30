//! A voice message that was recorded and waits in the message box can be heard before it is sent.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::unbounded_channel;

use super::sound::{Phase, Playing, Sound, SoundSource};
use crate::app::attach::Scope;
use crate::app::{App, OsRequest};
use crate::audio::{self, Format, Reported};
use crate::time::Instant;

impl App {
    /// Whether the open conversation has a recorded voice message waiting in the composer.
    pub(crate) fn has_waiting_voice_note(&self) -> bool {
        self.attachments()
            .iter()
            .any(|file| self.attach.voice(file).is_some())
    }

    /// Whether a waiting voice message in the open conversation can be played here.
    pub(crate) fn can_play_voice_note(&self) -> bool {
        self.has_waiting_voice_note() && self.audio.offered()
    }

    /// Whether a waiting voice message in the open conversation is currently playing.
    pub(crate) fn playing_voice_note_here(&self) -> bool {
        self.audio.is_draft_playing_in(self.attach_scope().as_ref())
    }

    /// `Alt-L` and the palette: plays the newest waiting voice message in the open
    /// conversation, or stops the waiting voice message that plays here.
    pub(in crate::app) fn play_voice_note(&mut self) {
        let Some(scope) = self.attach_scope() else {
            return;
        };
        if self.audio.is_draft_playing_in(Some(&scope)) {
            self.stop_audio();
            return;
        }
        let chosen = self
            .attach
            .files(Some(&scope))
            .iter()
            .rev()
            .find_map(|file| {
                self.attach
                    .voice(file)
                    .map(|voice| (voice.data(), voice.duration))
            });
        match chosen {
            Some((data, duration)) => self.start_draft_audio(scope, data, duration),
            None => self.show_toast("No voice message waiting in the composer"),
        }
    }

    /// Click on `▶` / `■` on waiting attachment `index`: plays that waiting voice
    /// message, or stops it if it is what plays.
    pub(in crate::app) fn play_voice_note_at(&mut self, index: usize) {
        if self.modal.is_some() || self.help_open || self.images.viewer_open() || self.video_open()
        {
            return;
        }
        if !crate::action::Action::PlayVoiceNote
            .available_with_voice(self.platform, self.browser_voice_enabled())
        {
            return;
        }
        let Some(scope) = self.attach_scope() else {
            return;
        };
        // Only a voice message recorded here plays (or is playing).
        let Some((key, data, duration)) = self
            .attach
            .files(Some(&scope))
            .get(index)
            .and_then(|file| self.attach.voice(file))
            .map(|voice| (voice.draft_key(), voice.data(), voice.duration))
        else {
            return;
        };
        if self.audio.is_draft_playing(&key) {
            self.stop_audio();
            return;
        }
        self.start_draft_audio(scope, data, duration);
    }

    fn start_draft_audio(
        &mut self,
        scope: Scope,
        data: crate::app::voice::VoiceData,
        duration: Duration,
    ) {
        if self.audio.take.is_some() {
            self.show_toast("Stop the recording before playing a sound");
            return;
        }
        match data {
            crate::app::voice::VoiceData::Bytes(bytes) => {
                let Some(formats) = self.audio.browser else {
                    self.show_toast("This browser cannot play audio here");
                    return;
                };
                if !formats.can(Format::OggOpus) {
                    self.show_toast("This browser cannot play Ogg/Opus previews here");
                    return;
                }
                // One playable medium at a time.
                self.drop_video();
                self.gallery_behind = None;
                self.stop_audio();
                self.drain_audio_controls();
                self.audio.next_id += 1;
                let id = self.audio.next_id;
                let (control, receiver) = unbounded_channel();
                let room_id = scope.0.clone();
                let key = crate::app::voice::DraftKey::Bytes(Arc::clone(&bytes));
                self.audio.current = Some(Sound {
                    id,
                    room_id,
                    source: SoundSource::Draft {
                        scope,
                        key,
                        duration,
                    },
                    phase: Phase::Playing(Playing {
                        control,
                        started: Instant::now(),
                        started_speed: self.audio.speed,
                        controllable: true,
                        reported: Reported::default(),
                    }),
                    stated: Some(Format::OggOpus),
                    voice: true,
                });
                self.audio.browser_control = Some((id, receiver));
                self.os_requests.push(OsRequest::PlayVoicePreview {
                    id,
                    bytes: bytes.to_vec(),
                    mime: Format::OggOpus.blob_type(),
                    speed: self.audio.speed,
                });
                self.dirty = true;
            }
            crate::app::voice::VoiceData::File(file) => {
                if self.audio.ssh {
                    self.show_toast("Audio plays on the machine matrix-rat runs on");
                    return;
                }
                let player = match self.audio.player.clone() {
                    Ok(player) => player,
                    Err(why) => {
                        self.show_toast(why.message());
                        return;
                    }
                };
                // One playable medium at a time.
                self.drop_video();
                self.gallery_behind = None;
                self.stop_audio();
                self.audio.next_id += 1;
                let id = self.audio.next_id;
                let (control, receiver) = unbounded_channel();
                let key = crate::app::voice::DraftKey::Path(file.path().to_owned());
                let room_id = scope.0.clone();
                let started_speed = player.applied_speed(self.audio.speed);
                self.audio.current = Some(Sound {
                    id,
                    room_id,
                    source: SoundSource::Draft {
                        scope,
                        key,
                        duration,
                    },
                    phase: Phase::Playing(Playing {
                        control,
                        started: Instant::now(),
                        started_speed,
                        controllable: false,
                        reported: Reported::default(),
                    }),
                    stated: None,
                    voice: true,
                });
                self.audio.start = Some(audio::Request {
                    id,
                    player,
                    file,
                    // Named by the shell, which starts the player.
                    socket: None,
                    speed: self.audio.speed,
                    control: receiver,
                });
                self.dirty = true;
            }
        }
    }

    /// Stops playback if a waiting voice note (not a timeline message) is playing.
    pub(in crate::app) fn stop_draft_audio(&mut self) {
        if self
            .audio
            .current
            .as_ref()
            .is_some_and(|sound| matches!(sound.source, SoundSource::Draft { .. }))
        {
            self.stop_audio();
        }
    }

    /// Stops playback if the waiting voice note identified by `key` is what plays.
    pub(in crate::app) fn stop_draft_audio_for(&mut self, key: &crate::app::voice::DraftKey) {
        if self.audio.is_draft_playing(key) {
            self.stop_audio();
        }
    }
}
