//! Recording a voice message: whether it is offered here, the setting that says with
//! what, and the recording itself from the first press to the note that waits in the
//! composer.
//!
//! One recording at a time. The mouse holds the microphone (letting go ends it; a
//! short click leaves it running until the next click), the key starts and the same
//! key ends it. However it ends, nothing is sent: the note waits with the files of the
//! conversation it was begun in, and goes when the user sends it.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::attach::Scope;
use super::{App, OsRequest};
use crate::action::{Action, Pane};
use crate::audio::record::{
    BROWSER_STOP_FALLBACK_MS, BROWSER_WARN_BEFORE, Failure, LimitStatus, Limits, RecordControl,
    RecordEvent, RecordRequest, RecordUpdate, RecordedAudio, Recording, limit_status,
};
use crate::audio::{self, TempAudio, recorder};
use crate::files::Source;
use crate::keymap::Context;
use crate::matrix::VoiceMeta;
use crate::time::Instant;
use crate::ui::Mic;

/// A press on the microphone shorter than this is a click: the recording runs on until
/// the next click. A longer one is a hold: letting go ends it. It also covers a
/// terminal that never says the button was let go.
const HOLD: Duration = Duration::from_millis(400);
/// Minimum time a browser recording must spend in [`TakePhase::Saving`] before `Esc` is
/// allowed to discard it (`BROWSER_STOP_FALLBACK_MS` + 1.5 s margin so `Esc` cannot
/// discard a normal save, e.g. remuxing a 10-minute take).
const BROWSER_SAVING_ESCAPE_AFTER: Duration =
    Duration::from_millis(BROWSER_STOP_FALLBACK_MS + 1_500);
/// What a recording is called among the waiting files; the room sees another, fixed
/// name (the worker's).
pub const VOICE_NAME: &str = "Voice message";

/// The recording that runs.
pub(in crate::app) struct Take {
    /// Answers about another are dropped.
    id: u64,
    /// The conversation it was begun in, where its note will wait.
    scope: Scope,
    control: UnboundedSender<RecordControl>,
    phase: TakePhase,
    /// When the take entered [`TakePhase::Saving`], if it has.
    saving_since: Option<Instant>,
    /// The mouse button went down on the microphone then and has not come up.
    held: Option<Instant>,
    elapsed: Duration,
    level: u16,
    /// Maximum allowed recording duration (5 min on terminal, 10 min on browser).
    longest: Duration,
    /// Optional pre-stop warning window (30 s on browser; `None` on terminal).
    warn_before: Option<Duration>,
    /// True once the one-shot pre-stop warning toast has been displayed.
    warned_end: bool,
    /// True when the engine auto-stopped this recording on hitting `longest`.
    full: bool,
}

/// Hand-written: the conversation is ids.
impl fmt::Debug for Take {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Take")
            .field("id", &self.id)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakePhase {
    /// The programs (or browser microphone request) were started; no sound has arrived.
    Starting,
    Running,
    /// Told to end: the encoder (or WebM -> Ogg remuxer) finishes, the note is prepared.
    Saving,
}

/// What is shown of the recording that runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingView {
    pub phase: TakePhase,
    pub elapsed: Duration,
    /// The loudest of the last moment, 0 to [`audio::MAX_AMPLITUDE`].
    pub level: u16,
    /// The mouse holds the microphone: letting go ends it.
    pub held: bool,
    /// Seconds remaining before auto-stop once inside the pre-stop warning window (30..=1).
    pub remaining: Option<u64>,
}

/// Backing storage of a waiting [`VoiceNote`]: an owner-only file on the terminal, or
/// shared Ogg/Opus bytes in memory in the browser.
#[derive(Clone)]
pub(super) enum VoiceData {
    File(Arc<TempAudio>),
    Bytes(Arc<[u8]>),
}

/// Stable identity for matching a waiting [`VoiceNote`] against a `Chosen` attachment or
/// active preview playback (`Arc::ptr_eq` distinguishes two in-memory recordings even if
/// their bytes are identical, and holding the `Arc` avoids any address reuse).
#[derive(Clone)]
pub(crate) enum DraftKey {
    Path(std::path::PathBuf),
    Bytes(Arc<[u8]>),
    /// A big file the browser holds (by its number): never a recording, never previewed.
    Picked(u64),
}

impl PartialEq for DraftKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Path(a), Self::Path(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => Arc::ptr_eq(a, b),
            (Self::Picked(a), Self::Picked(b)) => a == b,
            (Self::Path(_) | Self::Bytes(_) | Self::Picked(_), _) => false,
        }
    }
}

impl Eq for DraftKey {}

impl DraftKey {
    pub(crate) fn from_source(source: &Source) -> Self {
        match source {
            Source::Path(path) => Self::Path(path.clone()),
            Source::Bytes { data, .. } => Self::Bytes(Arc::clone(data)),
            Source::Picked(file) => Self::Picked(file.id()),
        }
    }

    pub(crate) fn matches_source(&self, source: &Source) -> bool {
        match (self, source) {
            (Self::Path(path), Source::Path(other)) => path == other,
            (Self::Bytes(bytes), Source::Bytes { data, .. }) => Arc::ptr_eq(bytes, data),
            (Self::Picked(id), Source::Picked(file)) => *id == file.id(),
            (Self::Path(_) | Self::Bytes(_) | Self::Picked(_), _) => false,
        }
    }
}

/// A voice message recorded here, waiting to be sent. Its file or bytes go with it (and
/// can be shared with the player while previewed without moving or removing it).
pub struct VoiceNote {
    data: VoiceData,
    pub duration: Duration,
    waveform: Vec<u16>,
}

/// Hand-written: the path names the user's folder, the waveform and bytes are what was said.
impl fmt::Debug for VoiceNote {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceNote").finish_non_exhaustive()
    }
}

impl VoiceNote {
    pub(super) fn from_file(file: TempAudio, duration: Duration, waveform: Vec<u16>) -> Self {
        Self {
            data: VoiceData::File(Arc::new(file)),
            duration,
            waveform,
        }
    }

    pub(super) fn from_bytes(ogg: Vec<u8>, duration: Duration, waveform: Vec<u16>) -> Self {
        Self {
            data: VoiceData::Bytes(Arc::from(ogg)),
            duration,
            waveform,
        }
    }

    pub(crate) fn draft_key(&self) -> DraftKey {
        match &self.data {
            VoiceData::File(file) => DraftKey::Path(file.path().to_owned()),
            VoiceData::Bytes(bytes) => DraftKey::Bytes(Arc::clone(bytes)),
        }
    }

    pub(super) fn matches_source(&self, source: &Source) -> bool {
        match (&self.data, source) {
            (VoiceData::File(file), Source::Path(path)) => file.path() == path,
            (VoiceData::Bytes(bytes), Source::Bytes { data, .. }) => Arc::ptr_eq(bytes, data),
            (VoiceData::File(_) | VoiceData::Bytes(_), _) => false,
        }
    }

    pub(super) fn to_source(&self) -> Source {
        match &self.data {
            VoiceData::File(file) => Source::Path(file.path().to_owned()),
            VoiceData::Bytes(bytes) => Source::Bytes {
                name: "voice-message.ogg".to_owned(),
                mime: "audio/ogg".to_owned(),
                data: Arc::clone(bytes),
                video: None,
                small: None,
            },
        }
    }

    /// A shared handle to the waiting note's file or bytes, for preview playback.
    pub(super) fn data(&self) -> VoiceData {
        self.data.clone()
    }

    /// What makes the file a voice message when it is sent.
    pub(super) fn meta(&self) -> VoiceMeta {
        VoiceMeta {
            duration: self.duration,
            waveform: self.waveform.clone(),
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(file: TempAudio, duration: Duration) -> Self {
        Self {
            data: VoiceData::File(Arc::new(file)),
            duration,
            waveform: Vec::new(),
        }
    }
}

/// Why there is no recording, in the user's words.
fn failure_text(failure: Failure, browser: bool) -> &'static str {
    match failure {
        Failure::Start => "The recorder could not be started",
        Failure::NoSound => "No sound arrived from the microphone",
        Failure::Capture => "The recorder ended before it recorded anything",
        Failure::Encoder => "The recording could not be encoded: nothing was kept",
        Failure::NotOpus => "The encoder did not write Ogg/Opus: nothing was kept",
        Failure::TooShort if browser => "Too short to keep: record for at least half a second",
        Failure::TooShort => "Too short to keep: hold the microphone while you speak",
        Failure::TooLarge => "The recording grew too large: nothing was kept",
        Failure::NotKept => "The recording could not be kept",
        Failure::PermissionDenied => {
            "Microphone access was denied: allow microphone permission for this site in your browser settings, then try again"
        }
        Failure::NoMicrophone => "No microphone was found on this device",
        Failure::MicBusy => "The microphone could not be opened (it may be in use by another app)",
        Failure::Unsupported => {
            "This browser cannot record voice messages (needs MediaRecorder with WebM/Opus)"
        }
        Failure::Unexpected => "Recording stopped unexpectedly",
    }
}

impl super::playback::AudioState {
    /// What the settings show for the recorder: `auto: parec + opusenc`,
    /// `auto: no microphone found`, or the command.
    pub fn recorder_setting_text(&self) -> String {
        use recorder::NoRecorder;
        if audio::is_auto(&self.recorder_setting) {
            return match &self.recorder {
                Ok(recorder) => format!("auto: {}", recorder.names()),
                Err(why) => format!("auto: {}", why.short()),
            };
        }
        let command = crate::text::sanitize_line(self.recorder_setting.trim());
        match &self.recorder {
            Ok(_) => command,
            Err(NoRecorder::NoEncoder) => format!("{command} (no Opus encoder found)"),
            Err(NoRecorder::BadCommand) => format!("{command} (could not be read)"),
            Err(_) => format!("{command} (not found)"),
        }
    }
}

impl App {
    /// Records whether the browser page provides `navigator.mediaDevices.getUserMedia`
    /// (in a secure context) and `MediaRecorder` with `audio/webm;codecs=opus`. Never
    /// prompts for microphone access.
    pub fn set_voice_recording_supported(&mut self, supported: bool) {
        self.audio.browser_record_supported = supported;
        if !supported {
            self.record_voice = false;
            self.cancel_recording();
        }
        self.dirty = true;
    }

    /// Whether the browser shell reported `MediaRecorder` + `audio/webm;codecs=opus`.
    pub(crate) fn browser_voice_supported(&self) -> bool {
        self.audio.browser_record_supported
    }

    /// Whether opt-in browser voice recording is both supported and switched on.
    pub(crate) fn browser_voice_enabled(&self) -> bool {
        self.platform.is_browser() && self.record_voice && self.audio.browser_record_supported
    }

    /// Why recording a voice message is not offered on this machine; `None` where it
    /// is: a capture program, an encoder and a plausible microphone are there (or in the
    /// browser, the opt-in setting is on and `MediaRecorder` + WebM/Opus are supported).
    pub(crate) fn recording_refused(&self) -> Option<recorder::NoRecorder> {
        if self.platform.is_browser() {
            return (!self.browser_voice_enabled()).then_some(recorder::NoRecorder::Missing);
        }
        self.audio.recorder.as_ref().err().copied()
    }

    /// What the microphone button of the composer shows. A recording that runs keeps
    /// its stop button whatever became of the recorder since.
    pub(crate) fn mic_button(&self) -> Mic {
        if !Action::RecordVoice.available_with_voice(self.platform, self.browser_voice_enabled()) {
            Mic::Hidden
        } else if self.audio.take.is_some() {
            Mic::Recording
        } else if self.recording_refused().is_some() {
            Mic::Hidden
        } else {
            Mic::Idle
        }
    }

    /// For the doctor: what the setting comes to, without the command itself.
    pub(super) fn recording_found(&self) -> crate::doctor::Recording {
        crate::doctor::Recording::from_choice(&self.audio.recorder)
    }

    /// What `setting` comes to on this machine as it is now. Nothing is run. Over
    /// SSH is what the player goes by too.
    fn look_for_recorder(&self, setting: &str) -> Result<recorder::Recorder, recorder::NoRecorder> {
        self.probes.recorder(setting, self.audio.ssh)
    }

    /// Whether a voice message can be recorded into this chat; says why not. Where a
    /// file could not be attached either: while editing, in a room not joined yet.
    fn can_record_here(&mut self) -> bool {
        if matches!(self.compose_mode, super::ComposeMode::Edit(_)) {
            self.show_toast("Finish editing before recording a voice message");
            false
        } else if let Some(hint) = self
            .room()
            .filter(|room| room.is_pending())
            .map(|room| room.kind.pending_hint())
        {
            self.show_toast(hint);
            false
        } else {
            self.room().is_some()
        }
    }

    /// Alt-M and the palette: starts a recording, or ends the one that runs and
    /// keeps it.
    pub(super) fn record_voice(&mut self) {
        if self.audio.take.is_some() {
            self.stop_recording();
        } else {
            self.start_recording(false);
        }
    }

    /// The mouse button went down on the microphone: a recording starts and is held,
    /// or the one that runs ends (its button is the stop sign).
    pub(super) fn press_mic(&mut self) {
        if self.modal.is_some() || self.help_open || self.images.viewer_open() || self.video_open()
        {
            return;
        }
        if !Action::RecordVoice.available_with_voice(self.platform, self.browser_voice_enabled()) {
            return;
        }
        if self.audio.take.is_some() {
            self.stop_recording();
        } else {
            self.start_recording(!self.platform.is_browser());
        }
    }

    /// Any left click elsewhere drops a stale mouse hold (e.g., if a release was
    /// missed outside the terminal) so releasing that other click does not end the
    /// recording.
    pub(super) fn clear_held_mic(&mut self) {
        if let Some(take) = &mut self.audio.take
            && take.held.take().is_some()
        {
            self.dirty = true;
        }
    }

    /// The mouse button came up, anywhere: a held recording ends, unless the press was
    /// only a click, which leaves it running until the next one.
    pub(super) fn release_mic(&mut self) {
        let Some(take) = &mut self.audio.take else {
            return;
        };
        let Some(pressed) = take.held.take() else {
            return;
        };
        self.dirty = true;
        if pressed.elapsed() >= HOLD {
            self.stop_recording();
        }
    }

    /// A recording for the event loop to start.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_record_start(&mut self) -> Option<RecordRequest> {
        self.audio.record_start.take()
    }

    /// Whether leaving now would lose a voice message recorded here: one that runs, or
    /// one that waits to be sent (or is on its way: the worker has not read it yet).
    /// The recordings are files of ours, removed at the next start.
    pub(crate) fn voice_at_stake(&self) -> bool {
        (self.audio.take.is_some() || !self.attach.voices.is_empty()) && !self.audio.leaving_anyway
    }

    /// Whether leaving now (quitting, or loading the browser's page again) waits, and
    /// why, in a toast: a voice message recorded here would be lost. It holds once: a
    /// second try within [`crate::recovery::LEAVE_AGAIN`] goes ahead (and the page's
    /// update then too, see [`App::reload_loses`]).
    pub(super) fn voice_holds_leaving(&mut self, how: crate::recovery::Leave) -> bool {
        use crate::recovery::{LEAVE_AGAIN, Leave};
        if !self.voice_at_stake() {
            self.audio.leave_asked = None;
            return false;
        }
        let now = Instant::now();
        let again = self.audio.leave_asked.is_some_and(|(asked, at)| {
            asked == how && now.saturating_duration_since(at) < LEAVE_AGAIN
        });
        if again {
            self.audio.leave_asked = None;
            // Chosen: an update that waits for it goes ahead, and the page no longer
            // asks before it goes.
            self.audio.leaving_anyway = true;
            return false;
        }
        self.audio.leave_asked = Some((how, now));
        let what = if self.audio.take.is_some() {
            "A voice message is being recorded"
        } else {
            "A voice message is not sent yet"
        };
        let again = match how {
            Leave::Quit => "Quit",
            Leave::Reload => "Reload",
        };
        self.show_toast(format!(
            "{what}. {again} again to leave anyway: it would be lost."
        ));
        true
    }

    /// What the composer shows of a recording begun in the open conversation.
    pub(crate) fn recording_here(&self) -> Option<RecordingView> {
        let scope = self.attach_scope()?;
        self.recording().filter(|_| {
            self.audio
                .take
                .as_ref()
                .is_some_and(|take| take.scope == scope)
        })
    }

    /// What the status line shows of the recording, wherever it was begun.
    pub(crate) fn recording(&self) -> Option<RecordingView> {
        self.audio.take.as_ref().map(|take| {
            let remaining = take.warn_before.and_then(|warn| {
                match limit_status(take.elapsed, take.longest, warn) {
                    LimitStatus::Warning { left_secs } => Some(left_secs),
                    LimitStatus::Ok | LimitStatus::Reached => None,
                }
            });
            RecordingView {
                phase: take.phase,
                elapsed: take.elapsed,
                level: take.level,
                held: take.held.is_some(),
                remaining,
            }
        })
    }

    /// The key that ends a recording, for the hints.
    pub(crate) fn record_key(&self) -> Option<&str> {
        self.keymap
            .label_in(Context::Composer, Action::RecordVoice)
            .or_else(|| self.keymap.label_for(Action::RecordVoice))
    }

    /// Enter under a recording sends nothing: says what to do first. False where no
    /// recording is in the way.
    pub(super) fn recording_refuses_send(&mut self) -> bool {
        let Some(view) = self.recording_here() else {
            return false;
        };
        let said = if view.phase == TakePhase::Saving {
            "Still saving the recording: wait a moment, then send it".to_owned()
        } else if self.key_bar_visible() {
            "The recording still runs: tap ■ to stop, then it can be sent".to_owned()
        } else {
            match self.record_key() {
                Some(key) => {
                    format!("The recording still runs: {key} ends it, then it can be sent")
                }
                None => "The recording still runs: end it first, then it can be sent".to_owned(),
            }
        };
        self.show_toast(said);
        true
    }

    /// Entering Edit mode under a recording is refused: says what to do first. False
    /// where no recording is in the way.
    pub(super) fn recording_refuses_edit(&mut self) -> bool {
        let Some(view) = self.recording_here() else {
            return false;
        };
        let said = if view.phase == TakePhase::Saving {
            "Still saving the recording: wait a moment before editing".to_owned()
        } else if self.key_bar_visible() {
            "The recording still runs: tap ■ to stop before editing a message".to_owned()
        } else {
            match self.record_key() {
                Some(key) => {
                    format!("The recording still runs: {key} ends it before editing a message")
                }
                None => "The recording still runs: end it before editing a message".to_owned(),
            }
        };
        self.show_toast(said);
        true
    }

    fn start_recording(&mut self, held: bool) {
        if !Action::RecordVoice.available_with_voice(self.platform, self.browser_voice_enabled()) {
            return;
        }
        if !self.can_record_here() {
            return;
        }
        if self.platform.is_browser() {
            let Some(scope) = self.attach_scope() else {
                return;
            };
            let limits = Limits::browser();
            // A sound or video that plays would be recorded with it; drain the old
            // sound's stop request before pushing StartRecording so ordering is explicit.
            self.drop_video();
            self.gallery_behind = None;
            self.stop_audio();
            self.drain_audio_controls();
            self.drain_record_controls();
            // A new recording: an earlier "leave anyway" was not about this one.
            self.audio.leaving_anyway = false;
            self.audio.next_id += 1;
            let id = self.audio.next_id;
            let (control, receiver) = unbounded_channel();
            self.audio.take = Some(Take {
                id,
                scope,
                control,
                phase: TakePhase::Starting,
                saving_since: None,
                // Browser uses tap-to-start / tap-to-stop.
                held: None,
                elapsed: Duration::ZERO,
                level: 0,
                longest: limits.longest,
                warn_before: Some(BROWSER_WARN_BEFORE),
                warned_end: false,
                full: false,
            });
            self.audio.browser_record_control = Some((id, receiver));
            self.os_requests
                .push(OsRequest::StartRecording { id, limits });
            self.dirty = true;
            return;
        }
        if self.recording_refused().is_some() {
            // The machine may have changed since it was looked at: a headset plugged
            // in, the sound server started. One more look before saying no.
            self.audio.recorder = self.look_for_recorder(&self.audio.recorder_setting);
        }
        if let Some(why) = self.recording_refused() {
            self.show_toast(why.message());
            return;
        }
        let (Ok(recorder), Some(dir), Some(scope)) = (
            self.audio.recorder.clone(),
            self.audio.dir.clone(),
            self.attach_scope(),
        ) else {
            self.show_toast("Voice messages cannot be recorded here");
            return;
        };
        // A sound or video that plays would be recorded with it.
        self.drop_video();
        self.gallery_behind = None;
        self.stop_audio();
        // A new recording: an earlier "leave anyway" was not about this one.
        self.audio.leaving_anyway = false;
        self.audio.next_id += 1;
        let id = self.audio.next_id;
        let limits = Limits::default();
        let (control, receiver) = unbounded_channel();
        self.audio.take = Some(Take {
            id,
            scope,
            control,
            phase: TakePhase::Starting,
            saving_since: None,
            held: held.then(Instant::now),
            elapsed: Duration::ZERO,
            level: 0,
            longest: limits.longest,
            warn_before: None,
            warned_end: false,
            full: false,
        });
        self.audio.record_start = Some(RecordRequest {
            id,
            capture: recorder.capture,
            encoder: recorder.encoder,
            dir,
            limits,
            control: receiver,
        });
        self.dirty = true;
    }

    /// Moves browser recorder control messages from `browser_record_control` into
    /// `os_requests` in order, mirroring [`App::drain_audio_controls`].
    pub(super) fn drain_record_controls(&mut self) {
        let Some((id, receiver)) = &mut self.audio.browser_record_control else {
            return;
        };
        let id = *id;
        let mut closed = false;
        loop {
            match receiver.try_recv() {
                Ok(control) => self
                    .os_requests
                    .push(OsRequest::RecordControl { id, control }),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => break,
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        if closed {
            self.audio.browser_record_control = None;
        }
    }

    /// Ends the recording and keeps it: its note will wait where it was begun.
    /// Nothing if none runs, or it is ending already. If the event loop has not even
    /// started the recorder yet, it is cleared without spawning.
    pub(super) fn stop_recording(&mut self) {
        if self.audio.record_start.take().is_some() {
            self.audio.take = None;
            self.dirty = true;
            return;
        }
        let Some(take) = &mut self.audio.take else {
            return;
        };
        if take.phase == TakePhase::Saving {
            return;
        }
        take.phase = TakePhase::Saving;
        take.saving_since = Some(Instant::now());
        take.held = None;
        // Its task gone already: its last word is on the way, or it was dropped.
        let _ = take.control.send(RecordControl::Stop);
        self.dirty = true;
    }

    /// Stops a running browser voice recording and keeps it as a draft (called by the web
    /// shell on `visibilitychange` -> hidden; plain window `blur` does not stop a browser
    /// recording so permission prompts cannot cancel the first take).
    pub fn stop_browser_recording(&mut self) {
        self.stop_recording();
    }

    /// Discards a recording that is still open (`Starting` or `Running`) in the open
    /// conversation — or `Saving` in the browser only after [`BROWSER_SAVING_ESCAPE_AFTER`]
    /// (`BROWSER_STOP_FALLBACK_MS` + margin), as a safety escape if the recorder truly
    /// stalls without throwing away a normal save. A terminal take that is already
    /// `Saving`, or belongs to another chat, is left untouched.
    pub(super) fn discard_active_recording(&mut self) -> bool {
        let browser_stalled = self.platform.is_browser()
            && self.audio.take.as_ref().is_some_and(|take| {
                take.phase == TakePhase::Saving
                    && take
                        .saving_since
                        .is_some_and(|since| since.elapsed() >= BROWSER_SAVING_ESCAPE_AFTER)
            });
        let active_here = self.recording_here().is_some_and(|view| {
            matches!(view.phase, TakePhase::Starting | TakePhase::Running) || browser_stalled
        });
        active_here && self.cancel_recording()
    }

    /// Cancels a recording that belongs to `room_id`, wherever the user is now.
    /// True if one was cancelled.
    pub(super) fn cancel_recording_in(&mut self, room_id: &str) -> bool {
        if self.recording_in(room_id) {
            self.cancel_recording()
        } else {
            false
        }
    }

    /// Whether a recording that belongs to `room_id` is under way (or being saved),
    /// wherever the user is now.
    pub(super) fn recording_in(&self, room_id: &str) -> bool {
        self.audio
            .take
            .as_ref()
            .is_some_and(|take| take.scope.0 == room_id)
    }

    /// Ends the recording and keeps nothing, at any moment of it. False if none ran.
    pub(crate) fn cancel_recording(&mut self) -> bool {
        // Not started yet: it never is.
        self.audio.record_start = None;
        let Some(take) = self.audio.take.take() else {
            return false;
        };
        // The channel going with `take` says the same.
        let _ = take.control.send(RecordControl::Cancel);
        self.dirty = true;
        true
    }

    /// Clears the engine's active recording state when the browser page hides
    /// (`pagehide` / bfcache) after the web shell has already stopped all microphone
    /// tracks synchronously, so restoring from bfcache never leaves the engine stuck in
    /// `Saving`.
    pub fn cancel_browser_recording(&mut self) {
        self.audio.record_start = None;
        self.audio.browser_record_control = None;
        if self.audio.take.take().is_some() {
            self.dirty = true;
        }
    }

    /// On every tick: a recording whose conversation is not the open one any more
    /// (another room, a thread opened or closed, the chat closed) ends and is kept.
    pub(super) fn recording_tick(&mut self) {
        let Some(take) = &self.audio.take else {
            return;
        };
        if self.attach_scope().as_ref() != Some(&take.scope) {
            self.stop_recording();
        }
    }

    pub fn on_recording(&mut self, update: RecordUpdate) {
        // Of a recording given up meanwhile: a file or bytes that came with it go with it.
        if self
            .audio
            .take
            .as_ref()
            .is_none_or(|take| take.id != update.id)
        {
            return;
        }
        self.dirty = true;
        match update.event {
            RecordEvent::Started => {
                if let Some(take) = &mut self.audio.take
                    && take.phase == TakePhase::Starting
                {
                    take.phase = TakePhase::Running;
                }
            }
            RecordEvent::Level { elapsed, level } => {
                let mut warn_toast: Option<String> = None;
                let mut hit_limit = false;
                if let Some(take) = &mut self.audio.take {
                    take.elapsed = elapsed;
                    take.level = level;
                    if take.phase == TakePhase::Running
                        && let Some(warn_before) = take.warn_before
                    {
                        match limit_status(elapsed, take.longest, warn_before) {
                            LimitStatus::Ok => {}
                            LimitStatus::Warning { left_secs } => {
                                if !take.warned_end {
                                    take.warned_end = true;
                                    warn_toast = Some(format!(
                                        "{left_secs} seconds left before recording stops"
                                    ));
                                }
                            }
                            LimitStatus::Reached => {
                                take.full = true;
                                hit_limit = true;
                            }
                        }
                    }
                }
                if let Some(text) = warn_toast {
                    self.show_toast(text);
                }
                if hit_limit {
                    self.stop_recording();
                }
            }
            RecordEvent::Done(mut recording) => {
                if let Some(take) = self.audio.take.take() {
                    recording.full |= take.full;
                    self.keep_recording(take.scope, recording);
                }
            }
            RecordEvent::Failed(failure) => {
                self.audio.take = None;
                self.show_toast(failure_text(failure, self.platform.is_browser()));
            }
            RecordEvent::Cancelled => self.audio.take = None,
        }
    }

    /// A finished recording joins the files waiting in the conversation it was begun
    /// in, also when that is not the open one any more. Where that conversation's room
    /// is gone, or the session, it is dropped, and its file/bytes with it.
    fn keep_recording(&mut self, scope: Scope, recording: Recording) {
        if self.logged_out || !self.rooms.iter().any(|room| room.id == scope.0) {
            return;
        }
        let duration = recording.duration;
        let waveform = recording.waveform.clone();
        let size = recording.size;
        let silent = recording.silent;
        let full = recording.full;
        if let Some(reason) = self.size_refusal(VOICE_NAME, size) {
            self.show_toast(reason);
            return;
        }
        let here = self.attach_scope().as_ref() == Some(&scope);
        let voice = match recording.into_audio() {
            RecordedAudio::File(file) => VoiceNote::from_file(file, duration, waveform),
            RecordedAudio::Bytes(bytes) => VoiceNote::from_bytes(bytes, duration, waveform),
        };
        self.attach.add_voice(scope.clone(), voice, size);
        // Like a pasted picture, it answers an `/upload` command being typed,
        // even if the user switched rooms or threads while recording.
        self.restore_draft_for(&scope);
        let said = if silent {
            "Only silence was recorded: is the microphone the right one?"
        } else if full && self.platform.is_browser() {
            "10-minute limit reached: recording stopped — listen, send, or discard it"
        } else if full {
            "The longest voice message was reached: the recording waits to be sent"
        } else if here {
            "Recorded: add a caption, or send it"
        } else {
            "Recorded: it waits in the chat it was begun in"
        };
        self.show_toast(said);
        if here
            && self.modal.is_none()
            && !self.help_open
            && !self.images.viewer_open()
            && !self.video_open()
        {
            self.set_focus(Pane::Composer);
        }
    }

    /// Enter on the voice recorder row: the setting is kept, and looked up at once.
    pub(super) fn set_audio_recorder(&mut self, text: &str) {
        let setting = if audio::is_auto(text) {
            "auto".to_owned()
        } else {
            text.trim().to_owned()
        };
        self.audio.recorder = self.look_for_recorder(&setting);
        self.audio.recorder_setting = setting.clone();
        self.save_setting("audio_recorder", setting);
        let said = match &self.audio.recorder {
            Ok(recorder) => format!("Voice messages are recorded with {}", recorder.names()),
            Err(why) => why.message().to_owned(),
        };
        self.show_toast(said);
    }

    /// For tests: the recorder is looked for on the machine `env` describes.
    #[cfg(test)]
    pub(crate) fn set_recorder_env(&mut self, env: recorder::Env) {
        self.probes = Box::new(crate::probes::TestProbes {
            recorder_env: env,
            ..Default::default()
        });
    }

    /// For tests: recording is offered, with two programs that are never started
    /// unless the test starts them.
    #[cfg(test)]
    pub(crate) fn set_test_recorder(&mut self, capture: recorder::Tool, encoder: recorder::Tool) {
        self.audio.recorder = Ok(recorder::Recorder::for_test(capture, encoder));
    }
}

#[cfg(test)]
impl App {
    pub(crate) fn start_test_recording(
        &mut self,
        elapsed: Duration,
    ) -> tokio::sync::mpsc::UnboundedReceiver<RecordControl> {
        let (tx, rx) = unbounded_channel();
        self.audio.next_id += 1;
        self.audio.take = Some(Take {
            id: self.audio.next_id,
            scope: self.attach_scope().expect("open room for test recording"),
            control: tx,
            phase: TakePhase::Running,
            saving_since: None,
            held: None,
            elapsed,
            level: 0,
            longest: Limits::default().longest,
            warn_before: None,
            warned_end: false,
            full: false,
        });
        rx
    }
}

#[cfg(test)]
mod tests;
