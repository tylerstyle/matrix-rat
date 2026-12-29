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
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::action::{Action, Pane};
    use crate::app::ComposeMode;
    use crate::audio::recorder::{Env, NoRecorder, Seen, Tool};
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::matrix::MatrixEvent;
    use crate::modal::Modal;
    use crate::time::given::GivenClock;
    use crate::ui::hit::{HitId, InputTarget};
    use crate::verify::GUARD;

    /// Whether a recording was begun; it is given up again.
    fn began(app: &mut App) -> bool {
        let began = app.take_record_start().is_some();
        app.cancel_recording();
        began
    }

    /// The task of the recording that runs says `event`.
    fn update(app: &mut App, event: RecordEvent) {
        let id = app.audio.next_id;
        app.on_recording(RecordUpdate { id, event });
    }

    /// The recording ends well: its file is in `dir`.
    fn done(app: &mut App, dir: &Bin, secs: u64) -> PathBuf {
        let file = TempAudio::voice(&dir.0, b"OggS and so on").unwrap();
        let path = file.path().to_owned();
        update(
            app,
            RecordEvent::Done(Recording::from_file(
                file,
                Duration::from_secs(secs),
                vec![100, 1024, 3],
                28_000,
                false,
                false,
            )),
        );
        path
    }

    /// The recording is under way: its request, as the event loop would take it.
    fn recording(app: &mut App) -> RecordRequest {
        let request = app.take_record_start().expect("a recording to start");
        update(app, RecordEvent::Started);
        request
    }

    fn told(request: &mut RecordRequest) -> Option<RecordControl> {
        request.control.try_recv().ok()
    }

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn tool(name: &str) -> Tool {
        Tool::new(PathBuf::from(format!("/nonexistent/{name}")), Vec::new())
    }

    fn offered() -> App {
        let mut app = App::demo();
        app.set_test_recorder(tool("capture"), tool("encoder"));
        // Never written to: the tests that keep a recording bring a folder.
        app.audio.dir = Some(PathBuf::from("/nonexistent/matrix-rat-voice"));
        app
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    fn screen(app: &mut App, width: u16) -> String {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut terminal = Terminal::new(TestBackend::new(width, 24)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn alt_m() -> InputEvent {
        InputEvent::Key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT))
    }

    /// A folder of programs that are never run, removed at the end.
    struct Bin(PathBuf);

    impl Bin {
        fn new(name: &str, programs: &[&str]) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "matrix-rat-voice-{name}-{}-{}",
                std::process::id(),
                crate::time::SystemTime::now()
                    .duration_since(crate::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let bin = Self(dir);
            for program in programs {
                bin.add(program);
            }
            bin
        }

        fn add(&self, program: &str) {
            use std::os::unix::fs::PermissionsExt;
            let path = self.0.join(program);
            std::fs::write(&path, "").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// A machine with these programs, a device that records and nothing else.
        fn env(&self) -> Env {
            Env {
                path: Some(self.0.clone().into_os_string()),
                home: None,
                seen: Seen {
                    alsa_capture: true,
                    ..Seen::default()
                },
                ssh: false,
            }
        }
    }

    impl Drop for Bin {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_test_app_offers_no_recording_whatever_the_machine_has() {
        let config = crate::config::Config::default();
        let mut app = App::new(&config, PathBuf::from("/nonexistent/themes"), None);
        assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));
        assert_eq!(app.mic_button(), Mic::Hidden);
        // Looking again finds the empty machine of the tests, not the real one.
        app.set_audio_recorder("auto");
        assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));
        assert_eq!(App::demo().mic_button(), Mic::Hidden);
        assert_eq!(offered().mic_button(), Mic::Idle);
    }

    #[test]
    fn the_microphone_is_drawn_and_clickable_only_where_recording_is_offered() {
        let symbols = &crate::ui::SYMBOLS;
        let mut app = App::demo();
        let text = screen(&mut app, 100);
        assert!(!text.contains(symbols.mic), "{text}");
        assert!(text.contains(symbols.clip), "{text}");
        assert!(app.hits.rect_of(HitId::Do(Action::RecordVoice)).is_none());

        let mut app = offered();
        let text = screen(&mut app, 100);
        let row = text
            .lines()
            .find(|line| line.contains(symbols.mic))
            .unwrap();
        // In the order microphone, paperclip, smiley.
        let at = |symbol: &str| row.find(symbol).unwrap();
        assert!(
            at(symbols.mic) < at(symbols.clip) && at(symbols.clip) < at(symbols.smiley),
            "{row}"
        );
        let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
        let clip = app.hits.rect_of(HitId::Do(Action::Attach)).unwrap();
        let smiley = app.hits.rect_of(HitId::Do(Action::OpenEmoji)).unwrap();
        assert_eq!((mic.width, clip.width, smiley.width), (2, 2, 2));
        assert_eq!((clip.x, smiley.x), (mic.x + 3, mic.x + 6));

        // While a recording runs the button is a stop sign, in the same place.
        app.perform(Action::RecordVoice);
        let text = screen(&mut app, 100);
        assert!(
            !text.contains(symbols.mic) && text.contains(symbols.stop),
            "{text}"
        );
        assert_eq!(app.hits.rect_of(HitId::Do(Action::RecordVoice)), Some(mic));
        // And it stays, should the recorder be gone meanwhile: it is what stops it.
        app.audio.recorder = Err(NoRecorder::Missing);
        assert_eq!(app.mic_button(), Mic::Recording);
        app.cancel_recording();
        assert_eq!(app.mic_button(), Mic::Hidden);
    }

    #[test]
    fn the_key_starts_a_recording_in_every_pane() {
        for pane in [Pane::Sidebar, Pane::Timeline, Pane::Composer] {
            let mut app = offered();
            app.set_focus(pane);
            app.on_event(alt_m());
            assert_eq!(app.mic_button(), Mic::Recording, "{pane:?}");
            assert!(began(&mut app), "{pane:?}");
            assert_eq!(app.mic_button(), Mic::Idle, "{pane:?}");
        }
    }

    #[test]
    fn the_key_starts_a_recording_and_the_same_key_ends_it_into_a_waiting_note() {
        let dir = Bin::new("key", &[]);
        let mut app = offered();
        app.on_event(alt_m());
        assert!(screen(&mut app, 100).contains("● starting…"));
        let mut request = recording(&mut app);
        update(
            &mut app,
            RecordEvent::Level {
                elapsed: Duration::from_secs(7),
                level: 1024,
            },
        );
        let stops = format!("{} stops", app.record_key().unwrap());
        let text = screen(&mut app, 100);
        let row = format!("● 0:07 █ · {stops} · Esc discards");
        assert!(text.contains(&row), "{text}");
        // The status line says it too, whatever covers the composer.
        assert_eq!(text.matches("● 0:07").count(), 2, "{text}");
        assert_eq!(told(&mut request), None);

        app.on_event(alt_m());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        assert!(screen(&mut app, 100).contains("● 0:07 saving…"));
        // It is ending: the key has nothing more to say, and the stop sign stays.
        app.on_event(alt_m());
        assert_eq!(told(&mut request), None);
        assert_eq!(app.mic_button(), Mic::Recording);

        let path = done(&mut app, &dir, 12);
        assert_eq!(app.mic_button(), Mic::Idle);
        assert_eq!(app.focus, Pane::Composer);
        let text = screen(&mut app, 100);
        assert!(text.contains("🎤 Voice message · 0:12 · "), "{text}");
        assert!(!text.contains("● 0:07"), "{text}");
        assert_eq!(app.attachments().len(), 1);
        assert!(path.exists());
        // Nothing went anywhere by itself: Enter sends it (here, in the demo, as a
        // row of its own), and its file goes.
        let before = app.messages().len();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.messages().len(), before + 1);
        let sent = &app.messages().last().unwrap().body;
        assert_eq!(sent, "🎤 Voice message · 0:12");
        assert!(app.attachments().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn holding_the_microphone_records_until_it_is_let_go_and_a_click_latches() {
        let mut app = offered();
        let _ = screen(&mut app, 100);
        let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);

        // Let go at once: that was a click, and the recording runs on.
        app.on_event(mouse(down, mic.x, mic.y));
        let mut request = recording(&mut app);
        assert!(screen(&mut app, 100).contains("let go to stop"));
        app.on_event(mouse(up, mic.x, mic.y));
        assert_eq!(told(&mut request), None);
        assert!(screen(&mut app, 100).contains(" stops · Esc discards"));
        // The next click, on what is the stop sign now, ends it; its letting go
        // says nothing more.
        app.on_event(mouse(down, mic.x, mic.y));
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.on_event(mouse(up, mic.x, mic.y));
        assert_eq!(told(&mut request), None);
        update(&mut app, RecordEvent::Failed(Failure::TooShort));
        assert!(toast(&app).starts_with("Too short to keep"));
        assert_eq!(app.mic_button(), Mic::Idle);

        // Held for real: letting go ends it, wherever the pointer is by then.
        app.on_event(mouse(down, mic.x, mic.y));
        let mut request = recording(&mut app);
        app.audio.take.as_mut().unwrap().held = Some(Instant::now() - HOLD);
        app.on_event(mouse(up, 0, 0));
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        // And the key ends a held one as well.
        app.cancel_recording();
        app.on_event(mouse(down, mic.x, mic.y));
        let mut request = recording(&mut app);
        app.on_event(alt_m());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
    }

    #[test]
    fn esc_discards_a_recording_wherever_the_keys_go_and_a_late_file_goes_with_it() {
        let dir = Bin::new("esc", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.set_focus(Pane::Timeline);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(told(&mut request), Some(RecordControl::Cancel));
        assert_eq!(app.mic_button(), Mic::Idle);
        assert_eq!(toast(&app), "The recording was discarded");
        // That was all Esc did.
        assert_eq!(app.focus, Pane::Timeline);
        // The task had finished meanwhile: what it brings is not kept.
        let path = done(&mut app, &dir, 5);
        assert!(!path.exists());
        assert!(app.attachments().is_empty());
        // With nothing recording, Esc is what it always was.
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.focus, Pane::Composer);

        // One that was not even started yet never is.
        app.perform(Action::RecordVoice);
        app.on_event(key(KeyCode::Esc));
        assert!(app.take_record_start().is_none());
    }

    #[test]
    fn enter_sends_nothing_from_under_a_recording() {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        for c in "hello".chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let before = app.messages().len();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.messages().len(), before);
        assert_eq!(app.composer.text(), "hello");
        assert!(toast(&app).starts_with("The recording still runs"));
        assert_eq!(app.mic_button(), Mic::Recording);

        // While a recording runs (even with draft text or empty composer), Submit / the
        // phone Send block stays dimmed and inert so it only lights up when a tap sends.
        assert!(!app.text_focus().unwrap().submit_enabled());
        app.composer.take();
        assert!(!app.text_focus().unwrap().submit_enabled());
        app.toast = None;
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::Submit));
        assert_eq!(app.messages().len(), before);
        assert!(app.toast.is_none());
    }

    #[test]
    fn leaving_the_chat_losing_the_window_and_suspending_end_it_and_keep_it() {
        let dir = Bin::new("leave", &[]);
        type Way = fn(&mut App);
        let ways: [(&str, Way); 4] = [
            ("another room", |app| app.open_room(1)),
            ("the window", |app| app.on_event(InputEvent::FocusLost)),
            ("suspend", |app| app.perform(Action::Suspend)),
            ("a tick elsewhere", |app| {
                app.active = 1;
                app.on_tick();
            }),
        ];
        for (name, way) in ways {
            let mut app = offered();
            let origin = app.attach_scope().unwrap();
            app.perform(Action::RecordVoice);
            let mut request = recording(&mut app);
            way(&mut app);
            assert_eq!(told(&mut request), Some(RecordControl::Stop), "{name}");
            // The note waits where it was begun, also when that is not open now.
            let path = done(&mut app, &dir, 3);
            assert!(path.exists(), "{name}");
            assert_eq!(app.attach.files(Some(&origin)).len(), 1, "{name}");
            if app.attach_scope().as_ref() != Some(&origin) {
                assert!(app.attachments().is_empty(), "{name}");
                assert_eq!(
                    toast(&app),
                    "Recorded: it waits in the chat it was begun in",
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn logging_out_gives_a_recording_up_and_removes_the_notes_that_wait() {
        let dir = Bin::new("logout", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let path = done(&mut app, &dir, 3);
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.reset_session();
        assert_eq!(told(&mut request), Some(RecordControl::Cancel));
        assert_eq!(app.mic_button(), Mic::Idle);
        assert!(!path.exists());
        // What its task still brings finds no session to wait in.
        let late = done(&mut app, &dir, 3);
        assert!(!late.exists());
    }

    #[test]
    fn a_failure_is_said_and_a_note_taken_off_again_loses_its_file() {
        let dir = Bin::new("fail", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let _request = app.take_record_start().unwrap();
        update(&mut app, RecordEvent::Failed(Failure::NoSound));
        assert_eq!(toast(&app), "No sound arrived from the microphone");
        assert_eq!(app.mic_button(), Mic::Idle);
        // An answer about another recording than the one that runs is dropped.
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        app.on_recording(RecordUpdate {
            id: app.audio.next_id - 1,
            event: RecordEvent::Failed(Failure::Encoder),
        });
        assert_eq!(app.mic_button(), Mic::Recording);

        let path = done(&mut app, &dir, 3);
        assert!(path.exists());
        // Backspace in the empty message takes the note off, as it does a file.
        app.on_event(key(KeyCode::Backspace));
        assert!(app.attachments().is_empty());
        assert!(!path.exists());
    }

    #[test]
    fn a_silent_recording_and_one_stopped_by_its_length_are_kept_and_said() {
        let dir = Bin::new("said", &[]);
        for (silent, full, said) in [
            (true, false, "Only silence was recorded"),
            (false, true, "The longest voice message was reached"),
        ] {
            let mut app = offered();
            app.perform(Action::RecordVoice);
            let _request = recording(&mut app);
            let file = TempAudio::voice(&dir.0, b"OggS").unwrap();
            update(
                &mut app,
                RecordEvent::Done(Recording::from_file(
                    file,
                    Duration::from_secs(300),
                    Vec::new(),
                    4,
                    silent,
                    full,
                )),
            );
            assert!(toast(&app).starts_with(said), "{}", toast(&app));
            assert_eq!(app.attachments().len(), 1);
        }
    }

    #[test]
    fn the_worker_is_handed_a_voice_message_with_its_length_and_waveform() {
        use crate::matrix::{MatrixCmd, MatrixHandle, OutgoingFile};
        use crate::model::{Room, RoomKind};
        let dir = Bin::new("worker", &[]);
        let mut app = offered();
        let (handle, mut commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms = vec![Room::new("!alpha", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let path = done(&mut app, &dir, 12);
        app.on_event(key(KeyCode::Enter));
        let mut sent = None;
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::SendFiles { files, .. } = command {
                sent = Some(files);
            }
        }
        let files: Vec<OutgoingFile> = sent.expect("the files to be sent");
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].source.path(), Some(path.as_path()));
        assert_eq!(
            files[0].voice,
            Some(VoiceMeta {
                duration: Duration::from_secs(12),
                waveform: vec![100, 1024, 3],
            })
        );
        // The worker reads the file some time later: it stays until it has answered.
        assert!(app.attachments().is_empty());
        assert!(path.exists());
        assert!(app.attach.sends_out());

        // Shutting down closes the command channel while keeping `app` (and the voice
        // file) alive so the worker can finish reading it before `app` drops.
        app.shut_down_worker();
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Shutdown)));
        assert!(matches!(
            commands.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(path.exists());
        drop(app);
        assert!(!path.exists());
    }

    /// Quitting throws away a voice message recorded here and not sent (its file
    /// goes at the next start), and one being recorded: the first Quit says so and
    /// waits, a second one within a few seconds goes ahead. Before, Quit left at once.
    #[test]
    fn quitting_with_a_voice_message_not_sent_asks_first() {
        let dir = Bin::new("quit", &[]);
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::Quit);
        assert!(app.should_quit(), "nothing recorded: Quit goes at once");

        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        assert!(app.voice_at_stake() && app.reload_held());
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));

        let _path = done(&mut app, &dir, 12);
        assert_eq!(app.attachments().len(), 1);
        app.audio.leave_asked = None;
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        assert_eq!(
            toast(&app),
            "A voice message is not sent yet. Quit again to leave anyway: it would be lost."
        );
        app.perform(Action::Quit);
        assert!(app.should_quit(), "asked twice: it goes");
    }

    #[test]
    fn ctrl_q_that_is_held_down_does_not_throw_a_voice_message_away() {
        crate::app::again::ctrl_q_that_is_held_down_does_not_quit(|| {
            let mut app = offered();
            app.set_focus(Pane::Composer);
            app.perform(Action::RecordVoice);
            let _request = recording(&mut app);
            app
        });
    }

    /// The session ends right after Ctrl-Q asked for another one: held down, it is still the
    /// press that asked, on the login form too. Pressed again there, it quits.
    #[test]
    fn ctrl_q_that_is_held_down_as_the_session_ends_does_not_quit_at_the_login() {
        let clock = GivenClock::start();
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let quit = InputEvent::Key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
        app.on_event(quit.clone());
        assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        clock.pass(GUARD / 2);
        app.on_event(quit.clone());
        assert!(!app.should_quit(), "nobody pressed it again");
        clock.pass(GUARD * 2);
        app.on_event(quit);
        assert!(app.should_quit(), "nothing is lost any more");
    }

    /// The same for the second one of a double click, whose first one asked in a notice: it
    /// does nothing on the login form that opened meanwhile. The next click does.
    #[test]
    fn a_double_click_as_the_session_ends_does_nothing_at_the_login() {
        let clock = GivenClock::start();
        let focus = |app: &App| match &app.modal {
            Some(Modal::Login(form)) => form.focus,
            _ => panic!("no login form"),
        };
        let mut login = offered();
        login.on_matrix(MatrixEvent::NeedLogin { reason: None });
        screen(&mut login, 80);
        let field = login
            .hits
            .rect_of(HitId::InputLabel(InputTarget::Login(2)))
            .unwrap();
        assert_ne!(focus(&login), 2);

        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        screen(&mut app, 80);
        let click = mouse(MouseEventKind::Down(MouseButton::Left), field.x, field.y);
        app.on_event(click.clone());
        app.perform(Action::Quit);
        assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        screen(&mut app, 80);
        assert_eq!(
            app.hits.rect_of(HitId::InputLabel(InputTarget::Login(2))),
            Some(field)
        );
        let before = focus(&app);
        clock.pass(GUARD / 2);
        app.on_event(click.clone());
        assert_eq!(focus(&app), before);
        clock.pass(GUARD);
        app.on_event(click);
        assert_eq!(focus(&app), 2);
    }

    /// "Quit again" was asked about the recording of the session that ended: for the next
    /// one's the first Quit asks anew, however soon it comes.
    #[test]
    fn a_question_before_leaving_is_not_answered_for_the_next_session() {
        use crate::matrix::MatrixEvent;
        let session = || {
            let mut app = offered();
            app.set_focus(Pane::Composer);
            app.perform(Action::RecordVoice);
            let request = recording(&mut app);
            (app, request)
        };
        let next_session = |app: &mut App| {
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            app.modal = None;
            app.on_matrix(MatrixEvent::LoggedIn {
                user_id: "@other:example.org".into(),
            });
            app.rooms = App::demo().rooms;
            app.set_focus(Pane::Composer);
        };
        let (mut app, _request) = session();
        app.perform(Action::Quit);
        assert!(!app.should_quit(), "asked");
        next_session(&mut app);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        app.perform(Action::Quit);
        assert!(!app.should_quit());
        assert!(toast(&app).starts_with("A voice message is being recorded. Quit again"));

        // Nor does "leave anyway" hold for a recording that waits there without one having
        // been begun (that takes it back).
        let (mut app, _request) = session();
        assert!(app.voice_holds_leaving(crate::recovery::Leave::Reload));
        assert!(!app.voice_holds_leaving(crate::recovery::Leave::Reload));
        assert!(!app.voice_at_stake(), "chosen");
        next_session(&mut app);
        let note = VoiceNote::from_bytes(b"OggS".to_vec(), Duration::from_secs(3), vec![100]);
        app.attach.voices.push(note);
        assert!(app.voice_at_stake());
    }

    /// Loading the browser's page again (an update another tab started, or the
    /// page closed) loses a voice message waiting to be sent: the page holds the reload
    /// and asks before it goes, as it does for a send on its way. Before, only sends and
    /// a recovery key held it.
    #[test]
    fn a_voice_message_not_sent_holds_a_reload_of_the_page() {
        let dir = Bin::new("reload", &[]);
        let mut app = offered();
        app.set_focus(Pane::Composer);
        assert!(!app.reload_held());
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let _path = done(&mut app, &dir, 3);
        assert!(app.reload_held() && !app.sends_out());
        assert_eq!(
            app.reload_loses(),
            super::super::ReloadLoses {
                files: true,
                ..Default::default()
            }
        );
        // Taken off the composer: nothing to lose any more.
        app.remove_attachment(0);
        assert!(!app.reload_held());

        // The Reload pill asks first; asked twice, the update goes ahead and the page
        // no longer holds it.
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let _path = done(&mut app, &dir, 3);
        // Recorded as in a terminal (the fake programs), then looked at as a page.
        app.set_platform(crate::platform::Platform::Browser);
        app.set_update_banner(super::super::UpdateBanner::Offer);
        app.perform(Action::ApplyUpdate);
        assert!(app.take_os_requests().is_empty());
        assert_eq!(
            toast(&app),
            "A voice message is not sent yet. Reload again to leave anyway: it would be lost."
        );
        assert!(app.reload_held());
        app.perform(Action::ApplyUpdate);
        assert_eq!(
            app.take_os_requests(),
            [super::super::OsRequest::ApplyUpdate]
        );
        assert!(!app.reload_held());
    }

    #[test]
    fn logging_out_during_a_send_suppresses_a_late_failure_toast() {
        use crate::matrix::{MatrixEvent, MatrixHandle};
        use crate::model::{Room, RoomKind};
        let dir = Bin::new("logout-send", &[]);
        let mut app = offered();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.rooms = vec![Room::new("!alpha", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let path = done(&mut app, &dir, 4);
        app.on_event(key(KeyCode::Enter));
        let send = app.attach.last_send();
        assert!(path.exists());

        app.reset_session();
        assert!(!path.exists());
        assert_eq!(toast(&app), "");
        app.on_matrix(MatrixEvent::FilesNotSent {
            send,
            reason: "The voice message does not exist".to_owned(),
        });
        assert_eq!(toast(&app), "");
    }

    #[test]
    fn debug_output_names_no_folder_file_or_conversation() {
        let dir = Bin::new("debug", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let _path = done(&mut app, &dir, 3);
        app.perform(Action::RecordVoice);
        let request = recording(&mut app);
        let shown = format!("{:?} {:?} {request:?}", app.audio, app.attach);
        let room = app.attach_scope().unwrap().0;
        for private in ["matrix-rat-voice", "voice-", room.as_str(), "nonexistent"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("voices: 1"), "{shown}");
    }

    #[test]
    fn with_a_popup_open_the_key_does_nothing() {
        let mut app = offered();
        app.perform(Action::OpenSettings);
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
        app.on_event(alt_m());
        app.perform(Action::RecordVoice);
        assert_eq!(toast(&app), "");
        assert!(matches!(app.modal, Some(Modal::Settings(_))));
    }

    #[test]
    fn the_palette_entry_runs_the_action_and_is_refused_where_nothing_records() {
        let find = |app: &App| -> (usize, bool) {
            let Some(Modal::Palette(palette)) = &app.modal else {
                panic!("the palette is not open");
            };
            (0..)
                .map_while(|index| palette.entry_at(index).map(|entry| (index, entry)))
                .find(|(_, entry)| {
                    entry.target == crate::palette::Target::Action(Action::RecordVoice)
                })
                .map(|(index, entry)| (index, entry.enabled))
                .expect("the entry is listed")
        };
        let mut app = offered();
        app.perform(Action::OpenPalette);
        let (index, enabled) = find(&app);
        assert!(enabled);
        app.run_palette_at(index);
        assert!(app.modal.is_none());
        assert!(began(&mut app));

        // Greyed where the machine cannot record: choosing it does nothing.
        let mut app = App::demo();
        app.perform(Action::OpenPalette);
        let (index, enabled) = find(&app);
        assert!(!enabled);
        app.run_palette_at(index);
        assert_eq!(toast(&app), "");
    }

    #[test]
    fn recording_is_refused_with_its_own_reason() {
        let mut app = App::demo();
        app.perform(Action::RecordVoice);
        assert_eq!(toast(&app), NoRecorder::NoMicrophone.message());
        assert!(toast(&app).contains("audio_recorder"));

        // While editing: said in words about recording, not about files.
        let mut app = offered();
        app.compose_mode = ComposeMode::Edit(0);
        app.perform(Action::RecordVoice);
        assert_eq!(
            toast(&app),
            "Finish editing before recording a voice message"
        );
        // That comes first, also where nothing records.
        let mut app = App::demo();
        app.compose_mode = ComposeMode::Edit(0);
        app.perform(Action::RecordVoice);
        assert!(toast(&app).starts_with("Finish editing"));
    }

    #[test]
    fn a_refused_recording_looks_at_the_machine_again() {
        let bin = Bin::new("again", &["arecord"]);
        let mut app = App::demo();
        app.set_recorder_env(bin.env());
        // Set by the event loop: there is somewhere to keep a recording.
        app.audio.dir = Some(PathBuf::from("/nonexistent/matrix-rat-voice"));
        app.perform(Action::RecordVoice);
        assert_eq!(toast(&app), "No Opus encoder found (opusenc or ffmpeg)");
        assert_eq!(app.mic_button(), Mic::Hidden);
        // The encoder is installed meanwhile: the next try finds it, and from then
        // on the button is there.
        bin.add("opusenc");
        assert_eq!(app.mic_button(), Mic::Hidden);
        app.perform(Action::RecordVoice);
        assert!(began(&mut app));
        assert_eq!(app.mic_button(), Mic::Idle);
        assert_eq!(app.audio.recorder_setting_text(), "auto: arecord + opusenc");
        // What is offered is not looked up again on every key.
        std::fs::remove_file(bin.0.join("arecord")).unwrap();
        app.perform(Action::RecordVoice);
        assert!(began(&mut app));
    }

    #[test]
    fn over_ssh_recording_is_refused_as_playing_is_unless_the_user_names_a_recorder() {
        let bin = Bin::new("ssh", &["arecord", "ffmpeg"]);
        let mut app = App::demo();
        app.set_recorder_env(bin.env());
        app.set_audio_recorder("auto");
        assert_eq!(app.mic_button(), Mic::Idle);

        // The far machine has a microphone and all the programs.
        app.audio.ssh = true;
        app.set_audio_recorder("auto");
        assert_eq!(app.recording_refused(), Some(NoRecorder::OverSsh));
        assert_eq!(toast(&app), NoRecorder::OverSsh.message());
        assert_eq!(app.audio.recorder_setting_text(), "auto: not over SSH");
        assert_eq!(app.mic_button(), Mic::Hidden);
        assert_eq!(app.recording_found(), crate::doctor::Recording::OverSsh);
        // Asking again changes nothing.
        app.perform(Action::RecordVoice);
        assert_eq!(toast(&app), NoRecorder::OverSsh.message());
        // In the palette it is greyed with that reason.
        assert_eq!(app.palette_context().record_refused, Some("not over SSH"));

        // A command of the user's own says they mean it.
        app.set_audio_recorder("arecord -q -t raw -f S16_LE -r 48000 -c 1");
        assert_eq!(app.recording_refused(), None);
        assert_eq!(app.mic_button(), Mic::Idle);
        assert_eq!(
            app.recording_found(),
            crate::doctor::Recording::Own(crate::audio::recorder::Encoder::Ffmpeg)
        );
    }

    #[test]
    fn the_recorder_setting_names_a_command_of_the_users() {
        let bin = Bin::new("setting", &["my-recorder", "ffmpeg"]);
        let mut app = App::demo();
        assert_eq!(
            app.audio.recorder_setting_text(),
            "auto: no microphone found"
        );
        // No microphone is seen on this machine: with a command that is not asked.
        app.set_recorder_env(Env {
            seen: Seen::default(),
            ..bin.env()
        });
        let command = format!("{} --raw", bin.0.join("my-recorder").display());
        app.set_audio_recorder(&command);
        assert_eq!(app.audio.recorder_setting_text(), command);
        assert_eq!(
            toast(&app),
            "Voice messages are recorded with my-recorder + ffmpeg"
        );
        assert_eq!(app.mic_button(), Mic::Idle);
        // Found on the path as well.
        app.set_audio_recorder("  my-recorder  ");
        assert_eq!(app.audio.recorder_setting, "my-recorder");
        assert_eq!(app.recording_refused(), None);

        app.set_audio_recorder("no-such-recorder-anywhere-really");
        assert_eq!(
            app.audio.recorder_setting_text(),
            "no-such-recorder-anywhere-really (not found)"
        );
        assert_eq!(
            toast(&app),
            "The recorder named in the settings was not found"
        );
        assert_eq!(app.mic_button(), Mic::Hidden);
        // A quote left open is not "not found".
        app.set_audio_recorder("my-recorder 'open");
        assert_eq!(
            app.audio.recorder_setting_text(),
            "my-recorder 'open (could not be read)"
        );
        assert!(toast(&app).contains("quote"));
        // Without an encoder the command is there, and that is what is said.
        std::fs::remove_file(bin.0.join("ffmpeg")).unwrap();
        app.set_audio_recorder("my-recorder");
        assert_eq!(
            app.audio.recorder_setting_text(),
            "my-recorder (no Opus encoder found)"
        );
        app.set_audio_recorder("  ");
        assert_eq!(app.audio.recorder_setting, "auto");
        assert_eq!(app.recording_refused(), Some(NoRecorder::NoMicrophone));

        let mut app = offered();
        assert_eq!(app.audio.recorder_setting_text(), "auto: capture + encoder");
        // Debug output names neither the setting nor the programs nor the folders.
        app.audio.recorder_setting = "/home/alice/bin/secret-recorder".to_owned();
        app.set_recorder_env(Env {
            path: Some("/home/alice/secret-bin".into()),
            ..Env::default()
        });
        app.set_test_recorder(tool("secret-capture"), tool("secret-encoder"));
        let shown = format!("{app:?}");
        assert!(shown.contains("recorder_auto: false"), "{shown}");
        for private in ["secret-", "/home/alice"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }

    #[test]
    fn editor_stops_a_running_recording_and_clears_an_unspawned_start() {
        let dir = Bin::new("editor", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.request_editor_with(Ok(vec!["fake-editor".to_owned()]));
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        assert!(app.take_editor_request().is_some());
        let path = done(&mut app, &dir, 5);
        assert!(path.exists());
        assert_eq!(app.attachments().len(), 1);

        // If `stop_recording` (via `$EDITOR`, `Suspend`, room change, etc.) arrives
        // before the event loop takes `record_start`, nothing is ever spawned.
        let mut app = offered();
        app.perform(Action::RecordVoice);
        app.request_editor_with(Ok(vec!["fake-editor".to_owned()]));
        assert!(app.take_record_start().is_none());
        assert_eq!(app.mic_button(), Mic::Idle);
        assert!(app.recording().is_none());

        let mut app = offered();
        app.perform(Action::RecordVoice);
        app.perform(Action::Suspend);
        assert!(app.suspend_requested);
        assert!(app.take_record_start().is_none());
        assert_eq!(app.mic_button(), Mic::Idle);
    }

    #[test]
    fn suspending_from_the_picture_viewer_stops_a_recording() {
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.on_viewer_key(KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert!(app.suspend_requested);
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
    }

    #[test]
    fn esc_lets_popups_go_first_and_never_discards_a_saving_or_other_room_recording() {
        let dir = Bin::new("esc-popups", &[]);
        let mut app = offered();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        update(
            &mut app,
            RecordEvent::Level {
                elapsed: Duration::from_secs(7),
                level: 512,
            },
        );

        // Emoji popup: Esc closes it, recording keeps running and status keeps ● 0:07.
        app.perform(Action::OpenEmoji);
        assert!(matches!(app.modal, Some(Modal::Emoji(_))));
        assert!(screen(&mut app, 100).contains("● 0:07"));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(told(&mut request), None);
        assert_eq!(app.mic_button(), Mic::Recording);

        // Settings popup with an edited field: first Esc leaves field edit, second
        // closes settings, recording still runs.
        app.perform(Action::OpenSettings);
        if let Some(Modal::Settings(menu)) = &mut app.modal {
            menu.editing = Some(crate::lineedit::LineEdit::from("auto"));
        }
        app.on_event(key(KeyCode::Esc));
        assert!(matches!(
            &app.modal,
            Some(Modal::Settings(menu)) if menu.editing.is_none()
        ));
        assert_eq!(told(&mut request), None);
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert_eq!(told(&mut request), None);

        // Help overlay: Esc closes help, recording still runs.
        app.perform(Action::ToggleHelp);
        assert!(app.help_open);
        app.on_event(key(KeyCode::Esc));
        assert!(!app.help_open);
        assert_eq!(told(&mut request), None);

        // Image viewer: Esc closes viewer, recording still runs.
        app.images.open_viewer(&crate::model::ImageInfo {
            key: crate::model::DEMO_IMAGE.to_owned(),
            source: crate::model::ImageSource::Demo,
            name: "photo.png".to_owned(),
            caption: None,
            dimensions: Some((10, 10)),
            size: Some(10),
            mime: None,
            sticker: false,
            blurhash: None,
            animated: None,
        });
        assert!(app.images.viewer_open());
        app.on_event(key(KeyCode::Esc));
        assert!(!app.images.viewer_open());
        assert_eq!(told(&mut request), None);

        // Saving in the open chat: Esc does NOT discard it (it does its normal job
        // instead, here returning focus from Timeline to Composer).
        app.set_focus(Pane::Timeline);
        app.on_event(alt_m());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(told(&mut request), None);
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(app.mic_button(), Mic::Recording);
        let path = done(&mut app, &dir, 7);
        assert!(path.exists());
        assert_eq!(app.attachments().len(), 1);

        // Saving in another room after switching rooms: Esc in the new room does NOT
        // discard the old room's recording.
        let origin = app.attach_scope().unwrap();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.open_room(1);
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(told(&mut request), None);
        let other_path = done(&mut app, &dir, 4);
        assert!(other_path.exists());
        assert_eq!(app.attach.files(Some(&origin)).len(), 2);
    }

    #[test]
    fn enter_refuses_starting_and_saving_recordings_with_accurate_toasts() {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let mut request = app.take_record_start().unwrap();
        let before = app.messages().len();

        // Starting: refuses and names the key that stops it.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.messages().len(), before);
        assert!(toast(&app).starts_with("The recording still runs"));
        assert!(toast(&app).contains(app.record_key().unwrap()));

        // Saving: refuses with a wait message, NOT telling the user to press Alt-M.
        update(&mut app, RecordEvent::Started);
        app.on_event(alt_m());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.messages().len(), before);
        assert_eq!(
            toast(&app),
            "Still saving the recording: wait a moment, then send it"
        );
    }

    #[test]
    fn thread_transitions_stop_a_recording_at_once() {
        let dir = Bin::new("thread", &[]);
        let mut app = offered();
        let room_scope = app.attach_scope().unwrap();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);

        // Opening a thread stops the room's recording immediately (before any tick).
        let msg_idx = app
            .messages()
            .iter()
            .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
            .unwrap();
        app.open_thread(msg_idx);
        assert!(app.thread_open());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        let path1 = done(&mut app, &dir, 3);
        assert!(path1.exists());
        assert_eq!(app.attach.files(Some(&room_scope)).len(), 1);
        assert!(app.attachments().is_empty());

        // Closing the thread stops a thread recording immediately.
        let thread_scope = app.attach_scope().unwrap();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.close_thread();
        assert!(!app.thread_open());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        let path2 = done(&mut app, &dir, 4);
        assert!(path2.exists());
        assert_eq!(app.attach.files(Some(&thread_scope)).len(), 1);

        // Jumping into a thread stops the room's recording immediately.
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.enter_thread_from_jump("$root".to_owned());
        assert!(app.thread_open());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
    }

    #[test]
    fn edit_and_edit_last_are_refused_while_recording() {
        let mut app = offered();
        let own_idx = app
            .messages()
            .iter()
            .rposition(|m| m.editable())
            .expect("demo room has an editable own message");
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);

        app.timeline.selected = Some(own_idx);
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(toast(&app).contains(app.record_key().unwrap()));

        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(toast(&app).contains(app.record_key().unwrap()));

        // While Saving: distinct wait toast.
        app.on_event(alt_m());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.perform(Action::EditLast);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(
            toast(&app),
            "Still saving the recording: wait a moment before editing"
        );
    }

    #[test]
    fn a_vanishing_room_cancels_its_recording_at_once() {
        use crate::matrix::{RoomCategory, RoomSummary};

        let dir = Bin::new("vanish", &[]);
        let mut app = offered();
        let kept_id = app.rooms[1].id.clone();
        let kept_name = app.rooms[1].name.clone();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);

        app.apply_rooms(vec![RoomSummary {
            id: kept_id,
            name: kept_name,
            category: RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage: Default::default(),
        }]);
        assert_eq!(told(&mut request), Some(RecordControl::Cancel));
        assert_eq!(app.mic_button(), Mic::Idle);
        assert_eq!(
            toast(&app),
            "That room is gone: the recording was discarded"
        );
        let late = done(&mut app, &dir, 3);
        assert!(!late.exists());
    }

    /// Demo room `index` as the worker lists it, with `lineage`.
    fn as_listed(
        app: &App,
        index: usize,
        lineage: crate::replaced::Lineage,
    ) -> crate::matrix::RoomSummary {
        crate::matrix::RoomSummary {
            id: app.rooms[index].id.clone(),
            name: app.rooms[index].name.clone(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: false,
            call_participants: 0,
            lineage,
        }
    }

    /// The list the worker sends once demo room 1, joined, continues demo room 0.
    fn replaced_list(app: &App) -> Vec<crate::matrix::RoomSummary> {
        use crate::replaced::Lineage;

        let old = Lineage {
            tombstoned: true,
            successor: Some(app.rooms[1].id.clone()),
            ..Lineage::default()
        };
        let new = Lineage {
            predecessor: Some(app.rooms[0].id.clone()),
            ..Lineage::default()
        };
        vec![as_listed(app, 0, old), as_listed(app, 1, new)]
    }

    /// A voice message is never lost to a room's replacement: the old room stays listed
    /// while one is recorded for it, while it waits there and while it is being sent;
    /// once it is sent, the old room leaves the list.
    #[test]
    fn a_replaced_room_stays_listed_until_its_voice_message_is_sent() {
        use crate::matrix::{MatrixEvent, MatrixHandle};

        let dir = Bin::new("replaced-sent", &[]);
        let mut app = offered();
        let (handle, _commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        let (old_id, new_id) = (app.rooms[0].id.clone(), app.rooms[1].id.clone());
        let origin = app.attach_scope().unwrap();
        let list = replaced_list(&app);
        let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        // The new room opened while it records: told to stop, and nothing discarded.
        app.open_room(1);
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        app.apply_rooms(list.clone());
        app.on_tick();
        assert!(at(&app, &old_id).is_some());
        assert_eq!(told(&mut request), None);
        assert!(app.recording_in(&old_id));
        // Saved: it waits in the old room, which stays.
        let path = done(&mut app, &dir, 3);
        assert!(path.exists());
        assert_eq!(app.attach.files(Some(&origin)).len(), 1);
        app.apply_rooms(list.clone());
        app.on_tick();
        let old = at(&app, &old_id).expect("listed while it waits");
        // Sent from there, the new room opened again: listed until the worker has it.
        app.open_room(old);
        app.set_focus(Pane::Composer);
        app.on_event(key(KeyCode::Enter));
        let send = app.attach.last_send();
        assert!(app.attach.files(Some(&origin)).is_empty());
        let new = at(&app, &new_id).unwrap();
        app.open_room(new);
        app.on_tick();
        app.apply_rooms(list);
        assert!(at(&app, &old_id).is_some());
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert!(at(&app, &old_id).is_none());
        assert!(app.is_left_out(&old_id));
    }

    /// A voice message for a replaced room that ends without being sent (the recording
    /// given up, or the message saved and then removed) lets the old room leave the list
    /// once another room is open.
    #[test]
    fn a_replaced_room_leaves_the_list_once_its_voice_message_is_discarded() {
        let dir = Bin::new("replaced-discarded", &[]);
        let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);

        // The recording given up while the new room is open.
        let mut app = offered();
        let old_id = app.rooms[0].id.clone();
        let list = replaced_list(&app);
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.open_room(1);
        app.apply_rooms(list.clone());
        assert!(at(&app, &old_id).is_some());
        assert_eq!(told(&mut request), Some(RecordControl::Stop));
        assert!(app.cancel_recording());
        app.on_tick();
        assert!(at(&app, &old_id).is_none());

        // Saved, then removed from the old room before another room is opened.
        let mut app = offered();
        let (old_id, new_id) = (app.rooms[0].id.clone(), app.rooms[1].id.clone());
        let list = replaced_list(&app);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        app.open_room(1);
        let path = done(&mut app, &dir, 3);
        assert!(path.exists());
        app.apply_rooms(list);
        let old = at(&app, &old_id).expect("listed while it waits");
        app.open_room(old);
        app.remove_attachment(0);
        assert!(app.attachments().is_empty());
        let new = at(&app, &new_id).unwrap();
        app.open_room(new);
        app.on_tick();
        assert!(at(&app, &old_id).is_none());
        assert!(!path.exists());
    }

    /// A room left out as replaced that then goes from the worker's list altogether (it
    /// was left elsewhere) ends a recording still aimed at it.
    #[test]
    fn a_left_out_room_that_goes_cancels_a_recording_still_aimed_at_it() {
        let dir = Bin::new("replaced-gone", &[]);
        let mut app = offered();
        let gone_id = app.rooms[0].id.clone();
        app.perform(Action::RecordVoice);
        let mut request = recording(&mut app);
        app.left_out_for_test(&gone_id);
        let list = vec![as_listed(&app, 0, Default::default())];
        app.apply_rooms(list);
        assert_eq!(told(&mut request), Some(RecordControl::Cancel));
        assert_eq!(
            toast(&app),
            "That room is gone: the recording was discarded"
        );
        let late = done(&mut app, &dir, 3);
        assert!(!late.exists());
    }

    #[test]
    fn clicking_elsewhere_clears_a_stale_mouse_hold_on_the_microphone() {
        let mut app = offered();
        let _ = screen(&mut app, 100);
        let mic = app.hits.rect_of(HitId::Do(Action::RecordVoice)).unwrap();
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);

        app.on_event(mouse(down, mic.x, mic.y));
        let mut request = recording(&mut app);
        app.audio.take.as_mut().unwrap().held = Some(Instant::now() - HOLD);
        assert!(screen(&mut app, 100).contains("let go to stop"));

        // Left-clicking elsewhere drops the stale hold; its release must not stop it.
        app.on_event(mouse(down, 0, 0));
        assert!(app.audio.take.as_ref().unwrap().held.is_none());
        assert!(!screen(&mut app, 100).contains("let go to stop"));
        app.on_event(mouse(up, 0, 0));
        assert_eq!(told(&mut request), None);
    }

    #[test]
    fn keep_recording_checks_size_limit_restores_upload_draft_and_hides_temp_name_on_send_error() {
        let dir = Bin::new("limits", &[]);
        let mut app = offered();
        // Recording larger than the server's limit is dropped with a clear toast.
        app.attach.limit = Some(10_000);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let too_big = done(&mut app, &dir, 12);
        assert!(!too_big.exists());
        assert!(app.attachments().is_empty());
        assert!(
            toast(&app).starts_with("Voice message is too large"),
            "{}",
            toast(&app)
        );
        assert!(!toast(&app).contains("voice-"));

        // Finishing while `/upload ` is typed restores the stashed caption draft.
        app.attach.limit = None;
        app.set_focus(Pane::Composer);
        app.composer.set_text("my caption");
        app.perform(Action::Attach);
        assert_eq!(app.composer.text(), "/upload ");
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        let path = done(&mut app, &dir, 4);
        assert!(path.exists());
        assert_eq!(app.composer.text(), "my caption");

        // If the server limit becomes smaller before Enter, toast names "Voice message".
        app.attach.limit = Some(5);
        app.on_event(key(KeyCode::Enter));
        assert!(
            toast(&app).starts_with("Voice message is too large"),
            "{}",
            toast(&app)
        );
        assert!(!toast(&app).contains("voice-"));

        // If the file vanished from disk before Enter, toast does not expose temp name.
        app.attach.limit = None;
        std::fs::remove_file(&path).unwrap();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(toast(&app), "The voice message is no longer available");
    }

    #[test]
    fn palette_menu_and_status_hint_offer_stop_recording_while_one_runs() {
        let mut app = offered();
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _request = recording(&mut app);
        // Even if the recorder disappears mid-recording, stopping stays offered.
        app.audio.recorder = Err(NoRecorder::Missing);

        // Status line hint says "stop recording" (wide enough for the 5th composer hint).
        let text = screen(&mut app, 180);
        assert!(text.contains("stop recording"), "{text}");

        // Palette entry says "Stop recording" and is enabled.
        let ctx = app.palette_context();
        assert!(ctx.recording);
        let palette = crate::palette::Palette::open(ctx);
        let entry = palette
            .entries
            .iter()
            .find(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
            .unwrap();
        assert!(entry.enabled);
        assert_eq!(entry.title, "Stop recording");

        // Composer context menu says "Stop recording".
        app.open_menu_by_key();
        let Some(Modal::Menu(menu)) = &app.modal else {
            panic!("composer menu did not open");
        };
        assert!(menu.items.iter().any(|item| item.label == "Stop recording"));
    }

    #[test]
    fn clicking_play_on_a_waiting_voice_note_plays_and_stops_it_without_removing_the_file() {
        use crate::audio::{Control, End, Kind, NoPlayer, PlayerEvent, PlayerUpdate};

        let alt_l = || InputEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
        let down = MouseEventKind::Down(MouseButton::Left);

        let dir = Bin::new("preview", &[]);
        let mut app = offered();
        app.set_focus(Pane::Composer);

        // No waiting note: Alt-L says so.
        app.on_event(alt_l());
        assert_eq!(toast(&app), "No voice message waiting in the composer");

        // Record a waiting voice note in demo mode (no Matrix worker needed).
        app.perform(Action::RecordVoice);
        let _rec = recording(&mut app);
        let path = done(&mut app, &dir, 12);
        assert!(path.exists());

        // Without a player: clicking ▶ explains why.
        let text = screen(&mut app, 100);
        assert!(text.contains("▶"), "{text}");
        let play_hit = app.hits.rect_of(HitId::AttachmentPlay(0)).unwrap();
        app.on_event(mouse(down, play_hit.x, play_hit.y));
        assert_eq!(toast(&app), NoPlayer::NoneFound.message());
        assert!(app.take_audio_start().is_none());

        // Over SSH: explains why.
        app.set_test_player(Kind::Other, dir.0.clone());
        app.audio.ssh = true;
        app.on_event(mouse(down, play_hit.x, play_hit.y));
        assert_eq!(toast(&app), "Audio plays on the machine matrix-rat runs on");
        assert!(app.take_audio_start().is_none());
        app.audio.ssh = false;

        // Click ▶: starts playback on the note's file; chip flips to ■ and shows 0:00 / 0:12.
        app.toast = None;
        app.on_event(mouse(down, play_hit.x, play_hit.y));
        let req = app.take_audio_start().expect("player request");
        assert_eq!(req.file.path(), path.as_path());
        let play_id = req.id;
        assert!(app.playing_voice_note_here());
        let text = screen(&mut app, 100);
        assert!(text.contains("■"), "{text}");
        assert!(text.contains("0:00 / 0:12"), "{text}");
        assert!(text.contains("stop voice"), "{text}");

        // Player finishes and drops its Arc<TempAudio>: the note's file MUST stay intact!
        drop(req);
        app.on_audio(PlayerUpdate {
            id: play_id,
            event: PlayerEvent::Ended(End::Finished),
        });
        assert!(!app.playing_voice_note_here());
        assert!(
            path.exists(),
            "playing must not remove the waiting note's file"
        );

        // Alt-L plays it; clicking ■ stops it, file still intact.
        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("player request via Alt-L");
        let _ = screen(&mut app, 100);
        let stop_hit = app.hits.rect_of(HitId::AttachmentPlay(0)).unwrap();
        app.on_event(mouse(down, stop_hit.x, stop_hit.y));
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
        drop(req);
        assert!(path.exists());

        // Starting a recording stops a playing waiting note; playing while recording is refused.
        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("player request");
        app.perform(Action::RecordVoice);
        let _rec = recording(&mut app);
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
        drop(req);
        assert!(!app.playing_voice_note_here());
        app.on_event(alt_l());
        assert_eq!(toast(&app), "Stop the recording before playing a sound");
        app.cancel_recording();

        // Opening a thread stops composer draft playback immediately.
        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("player request");
        let msg_idx = app
            .messages()
            .iter()
            .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
            .unwrap();
        app.open_thread(msg_idx);
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
        drop(req);
        app.close_thread();

        // Removing the waiting note (✕) stops its playback and unlinks once the player drops.
        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("player request");
        let _ = screen(&mut app, 100);
        let close_hit = app.hits.rect_of(HitId::Attachment(0)).unwrap();
        app.on_event(mouse(down, close_hit.x, close_hit.y));
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
        assert!(app.attachments().is_empty());
        drop(req);
        assert!(!path.exists());
    }

    /// Ctrl-C leaves a voice message that has just come back into the composer, and so it goes
    /// on playing. The next one takes it, and it stops.
    #[test]
    fn a_voice_message_that_has_just_come_back_plays_on_as_the_draft_is_cleared() {
        use crate::audio::{Control, Kind};

        let dir = Bin::new("back", &[]);
        let mut app = offered();
        app.set_test_player(Kind::Other, dir.0.clone());
        app.set_focus(Pane::Composer);
        app.perform(Action::RecordVoice);
        let _rec = recording(&mut app);
        let _path = done(&mut app, &dir, 5);
        app.on_event(key(KeyCode::Char('a')));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('l'),
            KeyModifiers::ALT,
        )));
        let mut req = app.take_audio_start().expect("player request");
        let (scope, note) = (app.attach_scope().unwrap(), app.attachments()[0].clone());
        app.note_file_back(scope, note.source);
        let clear = InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        app.on_event(clear.clone());
        assert!(app.composer.is_empty());
        assert_eq!(app.attachments().len(), 1);
        assert!(app.playing_voice_note_here());
        assert!(req.control.try_recv().is_err());
        app.after_a_pause();
        app.on_event(clear);
        assert!(app.attachments().is_empty());
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
    }

    #[test]
    fn multiple_waiting_voice_notes_can_be_played_removed_and_sent_independently() {
        use crate::audio::{Control, Kind};

        let alt_l = || InputEvent::Key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::ALT));
        let dir = Bin::new("multi", &[]);
        let mut app = offered();
        app.set_test_player(Kind::Other, dir.0.clone());
        app.set_focus(Pane::Composer);

        app.perform(Action::RecordVoice);
        let _r1 = recording(&mut app);
        let path1 = done(&mut app, &dir, 5);

        app.perform(Action::RecordVoice);
        let _r2 = recording(&mut app);
        let path2 = done(&mut app, &dir, 12);

        assert_eq!(app.attachments().len(), 2);
        let _ = screen(&mut app, 100);
        assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
        assert!(app.hits.rect_of(HitId::AttachmentPlay(1)).is_some());
        assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());
        assert!(app.hits.rect_of(HitId::Attachment(1)).is_some());

        // Alt-L plays the newest waiting note (index 1, 0:12).
        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("newest note plays");
        assert_eq!(req.file.path(), path2.as_path());

        // Removing the OTHER note (index 0) leaves index 1's playback running.
        app.remove_attachment(0);
        assert!(!path1.exists());
        assert!(req.control.try_recv().is_err());
        assert!(app.playing_voice_note_here());

        // Record a third note, then send both: stops playback and sends both notes.
        app.stop_audio();
        drop(req);
        app.perform(Action::RecordVoice);
        let _r3 = recording(&mut app);
        let path3 = done(&mut app, &dir, 8);
        assert_eq!(app.attachments().len(), 2);

        app.on_event(alt_l());
        let mut req = app.take_audio_start().expect("plays newest before send");
        let before = app.messages().len();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(req.control.try_recv(), Ok(Control::Stop));
        drop(req);
        assert_eq!(app.messages().len(), before + 2);
        assert_eq!(app.messages()[before].body, "🎤 Voice message · 0:12");
        assert_eq!(app.messages()[before + 1].body, "🎤 Voice message · 0:08");
        assert!(!path2.exists());
        assert!(!path3.exists());
    }

    #[test]
    fn voice_chip_and_recording_line_render_cleanly_at_80x24_and_narrow_widths() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        use ratatui::layout::Rect;

        let dir = Bin::new("widths", &[]);
        let mut app = offered();
        app.set_focus(Pane::Composer);

        // 80x24 while recording: full recording row fits cleanly.
        app.perform(Action::RecordVoice);
        let _req = recording(&mut app);
        update(
            &mut app,
            RecordEvent::Level {
                elapsed: Duration::from_secs(7),
                level: 1024,
            },
        );
        let text_80 = screen(&mut app, 80);
        assert!(
            text_80.contains("● 0:07 █ · Alt-M stops · Esc discards"),
            "{text_80}"
        );

        // 80x24 with waiting voice note: full chip + ▶ and ✕ clickable.
        let _path1 = done(&mut app, &dir, 12);
        let text_80 = screen(&mut app, 80);
        assert!(text_80.contains("🎤 Voice message · 0:12 · "), "{text_80}");
        assert!(text_80.contains("▶"), "{text_80}");
        assert!(text_80.contains("✕"), "{text_80}");
        assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
        assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());

        // Narrow screen (26 cols): drops size & label to `🎤 0:12 ▶  ✕`, both clickable!
        let text_26 = screen(&mut app, 26);
        assert!(text_26.contains("🎤 0:12"), "{text_26}");
        assert!(app.hits.rect_of(HitId::AttachmentPlay(0)).is_some());
        assert!(app.hits.rect_of(HitId::Attachment(0)).is_some());

        // Direct chip progressive-drop check across exact widths:
        // 30 cols -> drops size first ("🎤 Voice message · 0:12"), keeps ▶ and ✕.
        // 22 cols and 14 cols -> drops label next ("🎤 0:12"), keeps ▶ and ✕.
        let render_chip = |app: &App, w: u16, h: u16| -> (String, crate::ui::hit::HitMap) {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut hits = crate::ui::hit::HitMap::default();
            let files = app.attachments();
            terminal
                .draw(|frame| {
                    crate::ui::attach::draw(
                        frame,
                        files,
                        app.attach_scope().as_ref(),
                        &app.attach,
                        &app.audio,
                        app.platform,
                        app.browser_voice_enabled(),
                        &app.theme,
                        &mut hits,
                        Rect::new(0, 0, w, h),
                    );
                })
                .unwrap();
            (format!("{}", terminal.backend()), hits)
        };

        let (r30, h30) = render_chip(&app, 30, 1);
        assert!(r30.contains("🎤 Voice message · 0:12"), "{r30}");
        assert!(!r30.contains("kB"), "{r30}");
        assert!(h30.rect_of(HitId::AttachmentPlay(0)).is_some());
        assert!(h30.rect_of(HitId::Attachment(0)).is_some());

        for w in [22u16, 14u16] {
            let (row, hits) = render_chip(&app, w, 1);
            assert!(row.contains("🎤 0:12"), "width={w}: {row}");
            assert!(row.contains("▶"), "width={w}: {row}");
            assert!(row.contains("✕"), "width={w}: {row}");
            assert!(
                hits.rect_of(HitId::AttachmentPlay(0)).is_some(),
                "width={w}"
            );
            assert!(hits.rect_of(HitId::Attachment(0)).is_some(), "width={w}");
        }

        // Overflow single row with a voice note first uses 🎤, not 📎.
        app.perform(Action::RecordVoice);
        let _req2 = recording(&mut app);
        let _path2 = done(&mut app, &dir, 5);
        let (overflow, _) = render_chip(&app, 30, 1);
        assert!(overflow.contains("🎤 Voice message  +1 more"), "{overflow}");
        assert!(!overflow.contains("📎"), "{overflow}");
    }

    #[test]
    fn recording_finishing_after_room_or_thread_switch_restores_stashed_draft() {
        let dir = Bin::new("voice-switch-stash", &[]);
        let mut app = offered();
        // Room draft stashed by /upload, then switch to room 1 before recording finishes.
        app.composer.set_text("voice caption");
        app.perform(Action::Attach);
        assert_eq!(app.composer.text(), "/upload ");
        app.perform(Action::RecordVoice);
        let _req = recording(&mut app);
        app.open_room(1);
        assert_eq!(app.rooms[0].draft, "/upload ");
        let _path = done(&mut app, &dir, 4);
        assert_eq!(app.rooms[0].draft, "voice caption");
        app.open_room(0);
        assert_eq!(app.composer.text(), "voice caption");

        // Thread draft stashed by /upload, then close the thread before recording finishes.
        let msg_idx = app
            .messages()
            .iter()
            .position(|m| matches!(m.kind, crate::model::MsgKind::Text))
            .unwrap();
        app.open_thread(msg_idx);
        assert!(app.thread_open());
        app.composer.set_text("thread caption");
        app.perform(Action::Attach);
        assert_eq!(app.composer.text(), "/upload ");
        app.perform(Action::RecordVoice);
        let _req = recording(&mut app);
        app.close_thread();
        let _path = done(&mut app, &dir, 4);
        app.open_thread(msg_idx);
        assert_eq!(app.composer.text(), "thread caption");
    }

    #[test]
    fn composer_submit_is_disabled_while_recording_starts_runs_or_saves() {
        let dir = Bin::new("voice-submit-disabled", &[]);
        let mut app = offered();
        app.set_key_bar(true);
        // Empty composer: disabled.
        assert!(!app.composer_submit_enabled());
        // With draft text: enabled before recording starts.
        app.composer.set_text("hello");
        assert!(app.composer_submit_enabled());

        // Starting phase: disabled (Enter / Send block would refuse to send).
        app.perform(Action::RecordVoice);
        assert!(
            matches!(
                app.recording_here().map(|v| v.phase),
                Some(TakePhase::Starting)
            ),
            "expected Starting phase"
        );
        assert!(!app.composer_submit_enabled());
        assert!(!app.composer_send_available());

        // Running phase: disabled (with and without draft text).
        let _req = recording(&mut app);
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Running)
        );
        assert!(!app.composer_submit_enabled());
        app.composer.set_text("");
        assert!(!app.composer_submit_enabled());

        // Saving phase: still disabled until encoding finishes.
        app.perform(Action::RecordVoice);
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        assert!(!app.composer_submit_enabled());

        // Once the recording finishes and attaches as a file, Send lights up again.
        let _path = done(&mut app, &dir, 3);
        assert!(app.recording_here().is_none());
        assert!(app.composer_submit_enabled());
        assert!(app.composer_send_available());
    }

    #[test]
    fn browser_voice_is_off_by_default_and_refuses_when_unsupported() {
        use crate::modal::Setting;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_voice_recording_supported(false);
        app.set_key_bar(true);
        app.take_os_requests();

        assert_eq!(app.setting_value(Setting::RecordVoice), "not available");
        assert!(!app.browser_voice_enabled());
        assert_eq!(app.mic_button(), Mic::Hidden);
        assert!(!app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
        // Attempting to toggle ON when browser lacks MediaRecorder/WebM-Opus stays off.
        app.change_setting(Setting::RecordVoice, 0);
        assert!(!app.record_voice);
        assert!(toast(&app).contains("MediaRecorder"), "{}", toast(&app));
        assert!(app.take_os_requests().is_empty());

        // Phone key bar has no Rec chip while off.
        let bar_off = screen(&mut app, 41);
        assert!(!bar_off.contains("Rec"), "{bar_off}");

        // Supported browser still starts OFF by default and hides RecordVoice everywhere.
        app.set_voice_recording_supported(true);
        assert_eq!(app.setting_value(Setting::RecordVoice), "off");
        assert!(!app.browser_voice_enabled());
        assert_eq!(app.mic_button(), Mic::Hidden);
        assert!(!app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
        app.perform(Action::RecordVoice);
        app.press_mic();
        assert!(app.take_os_requests().is_empty());
        assert!(app.recording().is_none());

        // Palette hides RecordVoice while off.
        app.perform(Action::OpenPalette);
        if let Some(Modal::Palette(p)) = &app.modal {
            assert!(
                !p.entries
                    .iter()
                    .any(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
            );
        } else {
            panic!("expected palette");
        }
        app.modal = None;

        // Switching ON does NOT call StartRecording (mic asked only on first recording).
        app.change_setting(Setting::RecordVoice, 0);
        assert!(app.browser_voice_enabled());
        assert_eq!(app.setting_value(Setting::RecordVoice), "on");
        assert!(app.take_os_requests().is_empty());
        assert_eq!(app.mic_button(), Mic::Idle);
        assert!(app.binds(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::ALT)));
        let bar_on = screen(&mut app, 41);
        assert!(bar_on.contains("Rec"), "{bar_on}");

        // Palette exposes RecordVoice when ON.
        app.perform(Action::OpenPalette);
        if let Some(Modal::Palette(p)) = &app.modal {
            assert!(
                p.entries
                    .iter()
                    .any(|e| e.target == crate::palette::Target::Action(Action::RecordVoice))
            );
        } else {
            panic!("expected palette");
        }
        app.modal = None;

        // Help exposes RecordVoice only when ON (render tall enough to avoid scrolling).
        app.help_open = true;
        let mut help_term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 50)).unwrap();
        help_term.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let help_on = format!("{}", help_term.backend());
        assert!(help_on.contains("Record a voice message"), "{help_on}");
        app.help_open = false;

        // Toggling OFF hides everything again.
        app.change_setting(Setting::RecordVoice, 0);
        assert!(!app.browser_voice_enabled());
        assert_eq!(app.mic_button(), Mic::Hidden);
        app.toast = None;
        let bar_off2 = screen(&mut app, 41);
        assert!(!bar_off2.contains("Rec"), "{bar_off2}");
    }

    /// Whether the page had its turn since, or not: then it does not ask for the microphone.
    #[test]
    fn in_the_browser_a_session_that_ends_gives_the_recording_up() {
        use crate::audio::{Format, Formats};
        for begun in [false, true] {
            let mut app = App::demo();
            app.set_platform(crate::platform::Platform::Browser);
            app.set_audio_formats(Formats::default().with(Format::OggOpus, true));
            app.set_voice_recording_supported(true);
            app.record_voice = true;
            app.perform(Action::RecordVoice);
            let id = app.audio.next_id;
            if begun {
                app.take_os_requests();
                let event = RecordEvent::Started;
                app.on_recording(RecordUpdate { id, event });
            }
            app.on_matrix(crate::matrix::MatrixEvent::NeedLogin { reason: None });
            let mut asked = app.take_os_requests();
            asked.retain(|it| *it != OsRequest::ClearNoticeIcons);
            let control = RecordControl::Cancel;
            assert_eq!(asked, [OsRequest::RecordControl { id, control }]);
        }
    }

    #[test]
    fn browser_ten_minute_state_machine_warns_at_nine_thirty_and_stops_without_sending() {
        use crate::audio::Formats;
        use crate::matrix::{MatrixCmd, MatrixHandle, SyncStatus};
        use crate::modal::Setting;
        use crate::platform::Platform;

        let mut app = App::demo();
        let (handle, mut cmds) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        app.set_platform(Platform::Browser);
        app.set_audio_formats(Formats::default().with(crate::audio::Format::OggOpus, true));
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        // Tap / Alt-M starts recording (tap-to-start, never held on browser).
        app.press_mic();
        let reqs = app.take_os_requests();
        assert_eq!(reqs.len(), 1);
        let id = match reqs[0] {
            OsRequest::StartRecording { id, limits } => {
                assert_eq!(limits.longest, Duration::from_secs(600));
                id
            }
            ref other => panic!("expected StartRecording, got {other:?}"),
        };
        assert_eq!(app.recording_here().map(|v| v.held), Some(false));
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Started,
        });

        // At 9:29 (569 s): no warning yet.
        app.toast = None;
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Level {
                elapsed: Duration::from_secs(569),
                level: 200,
            },
        });
        assert_eq!(app.recording_here().unwrap().remaining, None);
        assert_eq!(toast(&app), "");
        assert!(app.take_os_requests().is_empty());

        // At 9:30 (570 s): one-shot 30-second hint toast and countdown in recording line.
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Level {
                elapsed: Duration::from_secs(570),
                level: 400,
            },
        });
        assert_eq!(app.recording_here().unwrap().remaining, Some(30));
        assert!(toast(&app).contains("30 seconds left"), "{}", toast(&app));
        let rendered = screen(&mut app, 100);
        assert!(
            rendered.contains("9:30") && rendered.contains("30s left"),
            "{rendered}"
        );

        // At 9:31 (571 s): countdown updates to 29s without repeating the toast.
        app.toast = None;
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Level {
                elapsed: Duration::from_secs(571),
                level: 300,
            },
        });
        assert_eq!(app.recording_here().unwrap().remaining, Some(29));
        assert_eq!(toast(&app), "");

        // At 10:00 (600 s): auto-stops (RecordControl::Stop), enters Saving, does NOT send.
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Level {
                elapsed: Duration::from_secs(600),
                level: 100,
            },
        });
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id,
                control: RecordControl::Stop,
            }]
        );
        while let Ok(cmd) = cmds.try_recv() {
            assert!(!matches!(cmd, MatrixCmd::SendFiles { .. }), "auto-sent!");
        }

        // Remuxed Ogg/Opus completes -> waiting chip (still NOT sent!), clear toast.
        let mut fake_ogg = vec![0u8; 40];
        fake_ogg[..4].copy_from_slice(b"OggS");
        fake_ogg[28..36].copy_from_slice(b"OpusHead");
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Done(Recording::from_bytes(
                fake_ogg.clone(),
                Duration::from_secs(600),
                vec![256, 1024, 512],
                false,
                true,
            )),
        });
        assert!(app.recording().is_none());
        assert_eq!(app.attachments().len(), 1);
        assert!(
            toast(&app).contains("10-minute limit reached"),
            "{}",
            toast(&app)
        );
        while let Ok(cmd) = cmds.try_recv() {
            assert!(!matches!(cmd, MatrixCmd::SendFiles { .. }), "auto-sent!");
        }

        // Preview playback uses PlayVoicePreview (no Media Session metadata) with audio/ogg.
        app.perform(Action::PlayVoiceNote);
        let preview_reqs = app.take_os_requests();
        assert_eq!(preview_reqs.len(), 1);
        assert!(matches!(
            &preview_reqs[0],
            OsRequest::PlayVoicePreview { bytes, mime: "audio/ogg", .. } if bytes == &fake_ogg
        ));
        let dbg = format!("{:?}", preview_reqs[0]);
        assert!(
            dbg.contains("bytes_len: 40") && !dbg.contains("OggS"),
            "{dbg}"
        );

        // Permission-denied failure gives clear browser-settings instruction.
        app.stop_audio();
        app.take_os_requests();
        app.perform(Action::RecordVoice);
        let id2 = match app.take_os_requests()[0] {
            OsRequest::StartRecording { id, .. } => id,
            ref other => panic!("{other:?}"),
        };
        app.on_recording(RecordUpdate {
            id: id2,
            event: RecordEvent::Failed(Failure::PermissionDenied),
        });
        assert!(
            toast(&app).contains("Microphone access was denied")
                && toast(&app).contains("browser settings"),
            "{}",
            toast(&app)
        );

        // Sending transmits Source::Bytes audio/ogg + VoiceMeta.
        app.perform(Action::Send);
        let mut sent_voice = false;
        while let Ok(cmd) = cmds.try_recv() {
            if let MatrixCmd::SendFiles { files, .. } = cmd {
                assert_eq!(files.len(), 1);
                let out = &files[0];
                let meta = out.voice.as_ref().expect("voice metadata");
                assert_eq!(meta.duration, Duration::from_secs(600));
                assert_eq!(meta.waveform, vec![256, 1024, 512]);
                match &out.source {
                    Source::Bytes { mime, data, .. } => {
                        assert_eq!(mime, "audio/ogg");
                        assert!(crate::audio::record::is_ogg_opus(data));
                    }
                    Source::Path(_) | Source::Picked(_) => panic!("expected in-memory bytes"),
                }
                sent_voice = true;
            }
        }
        assert!(sent_voice);
    }

    #[test]
    fn browser_recording_stops_on_room_change_and_cancels_on_esc_logout_and_toggle_off() {
        use crate::modal::Setting;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        // Esc discards and sends Cancel.
        app.perform(Action::RecordVoice);
        let id1 = match app.take_os_requests()[0] {
            OsRequest::StartRecording { id, .. } => id,
            _ => panic!("expected StartRecording"),
        };
        app.on_recording(RecordUpdate {
            id: id1,
            event: RecordEvent::Started,
        });
        assert!(app.discard_active_recording());
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id: id1,
                control: RecordControl::Cancel,
            }]
        );

        // Room switch stops recording (which releases mic tracks in web shell).
        app.perform(Action::RecordVoice);
        let id2 = match app.take_os_requests()[0] {
            OsRequest::StartRecording { id, .. } => id,
            _ => panic!("expected StartRecording"),
        };
        app.on_recording(RecordUpdate {
            id: id2,
            event: RecordEvent::Started,
        });
        app.perform(Action::OpenRoom(1));
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id: id2,
                control: RecordControl::Stop,
            }]
        );
        app.cancel_recording();
        app.take_os_requests();

        // Toggling setting off mid-recording sends Cancel immediately.
        app.perform(Action::RecordVoice);
        let id3 = match app.take_os_requests()[0] {
            OsRequest::StartRecording { id, .. } => id,
            _ => panic!("expected StartRecording"),
        };
        app.change_setting(Setting::RecordVoice, 0);
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id: id3,
                control: RecordControl::Cancel,
            }]
        );
    }

    #[test]
    fn browser_focus_lost_keeps_recording_and_pagehide_cancel_never_sticks_in_saving() {
        use crate::audio::{
            Control as AudioControl, End, Format, Formats, PlayerEvent, PlayerUpdate,
        };
        use crate::config::Config;
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
        use crate::keymap::Keymap;
        use crate::modal::Setting;
        use crate::platform::Platform;

        // Doctor unbound_with_voice hides unbound Alt-M on browser when OFF, reports when ON.
        let cfg = Config::parse("[keys.global]\nrecord_voice = \"none\"\n").unwrap();
        let (km, problems) = Keymap::from_config(&cfg);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            !crate::doctor::unbound_with_voice(&km, Platform::Browser, false)
                .contains(&"Record a voice message")
        );
        assert!(
            crate::doctor::unbound_with_voice(&km, Platform::Browser, true)
                .contains(&"Record a voice message")
        );

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_audio_formats(Formats::default().with(Format::OggOpus, true));
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        // Finding 1: plain window blur (FocusLost) while Starting (permission prompt open)
        // must NOT stop or cancel a browser recording.
        app.perform(Action::RecordVoice);
        let id = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Starting)
        );
        app.on_event(InputEvent::FocusLost);
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Starting)
        );
        assert!(app.take_os_requests().is_empty());

        // Plain blur while Running also keeps recording.
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Started,
        });
        app.on_event(InputEvent::FocusLost);
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Running)
        );
        assert!(app.take_os_requests().is_empty());

        // visibilitychange -> hidden calls stop_browser_recording(), which stops & keeps.
        app.stop_browser_recording();
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id,
                control: RecordControl::Stop,
            }]
        );

        // Finding 2 (unknown-id reply): Cancelled clears Saving cleanly so user isn't stuck.
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Cancelled,
        });
        assert!(app.recording_here().is_none());

        // Finding 2 (pagehide sync cancel): clears take without sticking in Saving on Stop.
        app.perform(Action::RecordVoice);
        let id2 = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.on_recording(RecordUpdate {
            id: id2,
            event: RecordEvent::Started,
        });
        app.cancel_browser_recording();
        assert!(app.recording_here().is_none());
        app.stop_browser_recording();
        assert!(app.recording_here().is_none());
        assert!(app.take_os_requests().is_empty());

        // Finding 2 + N2: Esc during a fresh browser Saving window does NOT discard a
        // normal save (e.g. remuxing a 10-minute take); only once Saving stalls past
        // BROWSER_SAVING_ESCAPE_AFTER does Esc discard it with a toast.
        app.perform(Action::RecordVoice);
        let id3 = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.stop_browser_recording();
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        app.take_os_requests();
        app.toast = None;
        app.set_focus(Pane::Timeline);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert_eq!(app.focus, Pane::Composer);
        assert_eq!(
            app.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        assert!(app.take_os_requests().is_empty());
        assert_eq!(toast(&app), "");
        app.audio.take.as_mut().unwrap().saving_since =
            Some(Instant::now() - BROWSER_SAVING_ESCAPE_AFTER - Duration::from_millis(10));
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Esc,
            KeyModifiers::NONE,
        )));
        assert!(!app.chat_closed());
        assert!(app.recording_here().is_none());
        assert_eq!(toast(&app), "The recording was discarded");
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id: id3,
                control: RecordControl::Cancel,
            }]
        );

        // Nit 9c: starting a recording while a preview plays emits AudioControl::Stop
        // strictly BEFORE StartRecording.
        let mut ogg = b"OggS".to_vec();
        ogg.resize(40, 0);
        app.perform(Action::RecordVoice);
        let id4 = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.on_recording(RecordUpdate {
            id: id4,
            event: RecordEvent::Done(Recording::from_bytes(
                ogg,
                Duration::from_secs(2),
                vec![100, 400],
                false,
                false,
            )),
        });
        app.perform(Action::PlayVoiceNote);
        let preview_id = match app.take_os_requests().as_slice() {
            [OsRequest::PlayVoicePreview { id, .. }] => *id,
            other => panic!("expected PlayVoicePreview, got {other:?}"),
        };
        app.perform(Action::RecordVoice);
        let ordered = app.take_os_requests();
        assert_eq!(ordered.len(), 2, "{ordered:?}");
        assert_eq!(
            ordered[0],
            OsRequest::AudioControl {
                id: preview_id,
                control: AudioControl::Stop,
            }
        );
        assert!(matches!(ordered[1], OsRequest::StartRecording { .. }));
        app.cancel_browser_recording();

        // Nit 9d: browser failed draft preview uses browser wording, terminal keeps original.
        app.perform(Action::PlayVoiceNote);
        let preview_id2 = match app.take_os_requests().as_slice() {
            [OsRequest::PlayVoicePreview { id, .. }] => *id,
            other => panic!("expected PlayVoicePreview, got {other:?}"),
        };
        app.on_audio(PlayerUpdate {
            id: preview_id2,
            event: PlayerEvent::Ended(End::Failed),
        });
        assert_eq!(
            toast(&app),
            "Could not play back the recorded voice message"
        );

        // Terminal FocusLost still stops recording, and failed draft keeps terminal wording.
        let dir = Bin::new("term-focus-and-draft", &[]);
        let mut term = offered();
        term.perform(Action::RecordVoice);
        let mut term_req = recording(&mut term);
        term.on_event(InputEvent::FocusLost);
        assert_eq!(
            term.recording_here().map(|v| v.phase),
            Some(TakePhase::Saving)
        );
        assert_eq!(term_req.control.try_recv(), Ok(RecordControl::Stop));
        done(&mut term, &dir, 2);
        term.set_test_player(crate::audio::Kind::Mpv, dir.0.clone());
        term.perform(Action::PlayVoiceNote);
        let play_req = term.take_audio_start().expect("terminal draft start");
        term.on_audio(PlayerUpdate {
            id: play_req.id,
            event: PlayerEvent::Ended(End::Failed),
        });
        assert_eq!(toast(&term), "The player could not play this file");
    }

    #[test]
    fn phone_keybar_stop_works_over_modals_and_phone_hints_use_stop_glyph() {
        use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers, ShellCommand};
        use crate::modal::Setting;
        use crate::platform::Platform;

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        app.perform(Action::RecordVoice);
        let id = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.on_recording(RecordUpdate {
            id,
            event: RecordEvent::Started,
        });

        // L6: phone recording banner, send-refusal toast, and edit-refusal toast say `■`,
        // not desktop `Alt-M`.
        let rendered = screen(&mut app, 41);
        assert!(rendered.contains("■ stops"), "{rendered}");
        assert!(!rendered.contains("Alt-M"), "{rendered}");
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert!(toast(&app).contains("tap ■ to stop"), "{}", toast(&app));
        assert!(!toast(&app).contains("Alt-M"), "{}", toast(&app));
        app.perform(Action::EditLast);
        assert!(
            toast(&app).contains("tap ■ to stop before editing"),
            "{}",
            toast(&app)
        );
        assert!(!toast(&app).contains("Alt-M"), "{}", toast(&app));

        // H3: tapping phone key bar ` ■ ` stops an active recording even while a modal
        // (e.g. Command Palette) is open on top.
        app.perform(Action::OpenPalette);
        assert!(app.modal.is_some());
        app.on_event(InputEvent::Shell(ShellCommand::RecordVoice));
        assert_eq!(app.recording().map(|v| v.phase), Some(TakePhase::Saving));
        assert_eq!(
            app.take_os_requests(),
            vec![OsRequest::RecordControl {
                id,
                control: RecordControl::Stop,
            }]
        );
    }

    #[test]
    fn record_chip_is_disabled_under_video_overlay_and_during_saving() {
        use crate::keybar::BarKey;
        use crate::modal::Setting;
        use crate::platform::Platform;
        use crate::ui::hit::HitId;
        use crate::video::Formats;
        use ratatui::style::Modifier;
        use ratatui::{Terminal, backend::TestBackend};

        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        app.set_coarse_pointer(true);
        app.set_key_bar(true);
        app.set_video_formats(Formats::ALL);
        app.set_voice_recording_supported(true);
        app.change_setting(Setting::RecordVoice, 0);
        app.take_os_requests();

        let render = |app: &mut App| {
            let mut terminal = Terminal::new(TestBackend::new(41, 24)).unwrap();
            terminal
                .draw(|frame| crate::ui::draw(frame, app))
                .expect("draw frame");
            let buf = terminal.backend().buffer().clone();
            let hit = app.hits.rect_of(HitId::KeyBar(BarKey::Record));
            (buf, hit)
        };

        // Idle Rec in open chat: interactive (hit present, not dimmed).
        let (buf, idle_hit) = render(&mut app);
        let rect = idle_hit.expect("idle Rec hit rect");
        let mid_y = rect.y + rect.height / 2;
        let idle_style = buf[(rect.x + 1, mid_y)].style();
        assert!(
            !idle_style.add_modifier.contains(Modifier::DIM),
            "idle Rec should be interactive: {idle_style:?}"
        );

        // H2: while a video overlay is open, idle Rec MUST be dimmed and inert (no hit).
        let vid_file = crate::model::Attachment {
            key: "mxc://example.org/v".to_owned(),
            name: "clip.mp4".to_owned(),
            size: Some(1024),
            kind: crate::model::MediaKind::Video,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                "mxc://example.org/v".into(),
            )),
            audio: None,
            mime: Some("video/mp4".to_owned()),
            gif_loop: false,
        };
        let (handle, _cmds) = crate::matrix::MatrixHandle::for_test();
        app.matrix = Some(handle);
        assert!(app.open_gallery_video("!a".to_owned(), "$v".to_owned(), vid_file, true));
        let (buf, video_hit) = render(&mut app);
        assert_eq!(video_hit, None, "Rec hit must be omitted under video");
        let under_video = buf[(rect.x + 1, mid_y)].style();
        assert!(
            under_video.add_modifier.contains(Modifier::DIM),
            "Rec must be dimmed while video overlay is open: {under_video:?}"
        );
        app.close_video();
        app.take_os_requests();

        // L8: active recording ` ■ ` is reversed/bright + interactive while Running,
        // then dimmed + inert (no hit) while Saving.
        app.perform(Action::RecordVoice);
        let rec_id = match app.take_os_requests().as_slice() {
            [OsRequest::StartRecording { id, .. }] => *id,
            other => panic!("expected StartRecording, got {other:?}"),
        };
        app.on_recording(RecordUpdate {
            id: rec_id,
            event: RecordEvent::Started,
        });
        let (buf, run_hit) = render(&mut app);
        let run_rect = run_hit.expect("Running ■ must have a hit rect");
        assert_eq!(run_rect.x, rect.x, "■ must not shift horizontally");
        assert_eq!(run_rect.width, rect.width);
        let run_mid_y = run_rect.y + run_rect.height / 2;
        let running_stop = buf[(run_rect.x + 1, run_mid_y)].style();
        assert!(
            running_stop.add_modifier.contains(Modifier::REVERSED)
                && !running_stop.add_modifier.contains(Modifier::DIM),
            "Running ■ must be bright reversed: {running_stop:?}"
        );
        app.stop_browser_recording();
        let (buf, save_hit) = render(&mut app);
        assert_eq!(save_hit, None, "Saving ■ must be inert (no hit rect)");
        let saving_stop = buf[(run_rect.x + 1, run_mid_y)].style();
        assert!(
            saving_stop.add_modifier.contains(Modifier::DIM),
            "Saving ■ must be dimmed: {saving_stop:?}"
        );
    }
}
