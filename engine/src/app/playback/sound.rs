//! The one sound there may be: what it belongs to, whether it loads or plays, and where in it
//! the player is.

use std::fmt;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use crate::app::attach::Scope;
use crate::audio::{Control, Format, PlaybackSpeed, Reported};
use crate::model::{AudioMeta, Message};
use crate::time::Instant;

/// What plays: a voice or audio message in the timeline, or a recorded voice note
/// waiting in the composer.
pub(super) enum SoundSource {
    Message {
        message_id: String,
        /// The message's event, where it has one. A thread shows its first message under
        /// another id than the room does: the event says it is the same message.
        event: Option<String>,
        /// The file's address: with the message's id, which message this is.
        key: String,
    },
    Draft {
        scope: Scope,
        key: crate::app::voice::DraftKey,
        duration: Duration,
    },
}

/// The sound: for which message or waiting voice note, and how far it got.
pub(super) struct Sound {
    /// Answers about another are dropped.
    pub(super) id: u64,
    pub(super) room_id: String,
    pub(super) source: SoundSource,
    pub(super) phase: Phase,
    /// The kind of file the message says it is (for the browser, which may not play it).
    pub(super) stated: Option<Format>,
    /// A voice message, not other audio (the browser's lock screen says which).
    pub(super) voice: bool,
}

impl Sound {
    /// Whether `message` is the one this sound belongs to.
    pub(super) fn belongs_to(&self, message: &Message) -> bool {
        let SoundSource::Message {
            message_id,
            event,
            key,
        } = &self.source
        else {
            return false;
        };
        let same = *message_id == message.id
            || event
                .as_deref()
                .is_some_and(|event| message.event_id() == Some(event));
        same && message.file.as_ref().is_some_and(|file| file.key == *key)
    }

    /// Whether this sound is a preview of the waiting voice note identified by `key`.
    pub(super) fn is_draft(&self, key: &crate::app::voice::DraftKey) -> bool {
        matches!(&self.source, SoundSource::Draft { key: k, .. } if k == key)
    }

    pub(super) fn draft_scope(&self) -> Option<&Scope> {
        match &self.source {
            SoundSource::Draft { scope, .. } => Some(scope),
            SoundSource::Message { .. } => None,
        }
    }
}

impl fmt::Debug for Sound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sound")
            .field("id", &self.id)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(super) enum Phase {
    /// The file is on its way.
    Loading,
    Playing(Playing),
}

#[derive(Debug)]
pub(super) struct Playing {
    pub(super) control: UnboundedSender<Control>,
    pub(super) started: Instant,
    /// Playback speed in effect when this player process started (for non-controllable
    /// players like `ffplay` whose elapsed estimate scales with speed).
    pub(super) started_speed: PlaybackSpeed,
    /// mpv answers on its socket: the position is its own, pause and seek work.
    pub(super) controllable: bool,
    pub(super) reported: Reported,
}

/// What the timeline shows of the sound, on its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioView {
    Loading,
    Playing {
        position: Duration,
        length: Option<Duration>,
        paused: bool,
    },
}

impl Sound {
    /// Where it is: mpv's word where mpv answers, else the time since the player
    /// started. `meta`: what the message says about the sound.
    pub(super) fn view(&self, meta: Option<&AudioMeta>) -> AudioView {
        let Phase::Playing(playing) = &self.phase else {
            return AudioView::Loading;
        };
        let fallback_len = match &self.source {
            SoundSource::Message { .. } => meta.and_then(|meta| meta.duration),
            SoundSource::Draft { duration, .. } => Some(*duration),
        };
        let length = playing.reported.length.or(fallback_len);
        let position = match playing.reported.position {
            Some(at) if playing.controllable => at,
            _ => playing
                .started
                .elapsed()
                .mul_f64(playing.started_speed.factor()),
        };
        AudioView::Playing {
            position: length.map_or(position, |length| position.min(length)),
            length,
            paused: playing.reported.paused,
        }
    }
}
