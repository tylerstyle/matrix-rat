//! Voice messages and audio played in here (see `crate::audio`): the one sound there
//! may be, the actions that start, stop, pause and move it, and what the worker (the
//! file) and the player (where it is, how it ended) answer.
//!
//! A sound belongs to the room it was started in. It stops on `x` on its message again
//! (or a click on its `■`), when another one starts, when another room is opened or the
//! chat is closed, when the room is left, when its message is deleted, on logging out, on
//! `Ctrl-Z` and on quitting. It goes on while scrolling, selecting other messages, in
//! popups, and in a thread of its room, also one where its message is not shown: there
//! `x` with no voice or audio message selected (or "Stop audio" in the palette) stops it.
//! `Esc` gives up a download that is on its way.
//!
//! In the browser the page plays it (`set_audio_formats`): the key or tap that starts a
//! sound asks the page to get its audio element ready inside that gesture
//! (`OsRequest::UnlockAudio`), the bytes go to it (`OsRequest::PlayAudio`), what is sent
//! on the sound's control channel follows them (`OsRequest::AudioControl`), and the
//! element answers as a player here does (`on_audio`). A kind of file the browser said it
//! cannot play is not fetched. A sound readied for that does not come (given up while it
//! loads, its download failed, its bytes showed a kind the page cannot play) lets the
//! element go again (`OsRequest::ReleaseAudio`).
//!
//! | File | Holds |
//! |---|---|
//! | `sound.rs` | the sound: whose it is, and where in it the player is |
//! | `voice_note.rs` | a recorded message that is heard before it is sent |
//! | `speed.rs` | how fast it plays |
//! | `browser.rs` | what only the browser needs |
//!
//! In here is what the app keeps of it all ([`AudioState`]), starting and stopping, and the answers.

mod browser;
mod sound;
mod speed;
mod voice_note;

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(test)]
use std::time::Duration;

use browser::cannot_play;
use sound::{Phase, Playing, Sound, SoundSource};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use super::attach::Scope;
use super::worker_restart::STOPPED;
use super::{App, OsRequest};
use crate::action::Action;
use crate::audio::recorder::{NoRecorder, Recorder};
use crate::audio::{
    self, Control, End, Fetched, Format, Formats, NoPlayer, PlaybackSpeed, Player, PlayerEvent,
    PlayerUpdate, Reported,
};
use crate::images::human_size_up;
use crate::keymap::Context;
use crate::matrix::MatrixCmd;
use crate::model::{MediaKind, Message, MsgKind, Room};
use crate::palette::AudioCaps;
use crate::time::Instant;

pub use sound::AudioView;

/// The sound there is, and what plays it.
pub struct AudioState {
    /// The `audio_player` setting as written.
    pub setting: String,
    /// What the setting comes to on this system; looked up again when it changes.
    player: Result<Player, NoPlayer>,
    /// Playback speed (`audio_speed` setting): `1×`, `1.25×`, `1.5×`, or `2×`.
    pub speed: PlaybackSpeed,
    /// The `audio_recorder` setting as written.
    pub recorder_setting: String,
    /// What records a voice message here, or why nothing does; looked up again when
    /// the setting changes (see `voice.rs`).
    pub(super) recorder: Result<Recorder, NoRecorder>,
    /// The recording that runs, if one does (see `voice.rs`).
    pub(super) take: Option<super::voice::Take>,
    /// When a reload of the page was last held up because it would lose a voice message
    /// recorded here (see `voice.rs`).
    pub(super) leave_asked: Option<Instant>,
    /// The user chose to leave anyway: what was recorded no longer holds a reload.
    /// Cleared when a new recording begins.
    pub(super) leaving_anyway: bool,
    /// A recording to start; the event loop takes it (see [`App::take_record_start`]).
    pub(super) record_start: Option<audio::record::RecordRequest>,
    /// Over SSH a sound would play on the far machine, and its microphone would
    /// record: neither is offered.
    pub(super) ssh: bool,
    /// The private folder for the copies and mpv's sockets; set by the event loop.
    pub(super) dir: Option<PathBuf>,
    /// The browser plays sounds itself, in its page's audio element: the kinds it said it
    /// can play. `None` in the terminal, which has its players.
    browser: Option<Formats>,
    /// The browser's sound's control channel: what is sent on it goes to the page as
    /// [`OsRequest::AudioControl`] (see [`App::drain_audio_controls`]).
    browser_control: Option<(u64, UnboundedReceiver<Control>)>,
    /// Whether the browser page reported `MediaRecorder` + `audio/webm;codecs=opus`.
    pub(super) browser_record_supported: bool,
    /// The browser's recorder control channel: drained to [`OsRequest::RecordControl`].
    pub(super) browser_record_control:
        Option<(u64, UnboundedReceiver<audio::record::RecordControl>)>,
    /// Sounds and recordings are numbered from the same count.
    pub(super) next_id: u64,
    current: Option<Sound>,
    /// A player to start; the event loop takes it (see [`App::take_audio_start`]).
    pub(super) start: Option<audio::Request>,
    /// What was last shown of the position, to redraw only when that changes.
    shown: Option<(u64, bool)>,
}

/// Before the app knows its system: no player (what the demo and tests start with).
impl Default for AudioState {
    fn default() -> Self {
        Self {
            setting: "auto".to_owned(),
            player: Err(NoPlayer::NoneFound),
            speed: PlaybackSpeed::X1,
            recorder_setting: "auto".to_owned(),
            recorder: Err(NoRecorder::NoMicrophone),
            take: None,
            leave_asked: None,
            leaving_anyway: false,
            record_start: None,
            ssh: false,
            dir: None,
            browser: None,
            browser_control: None,
            browser_record_supported: false,
            browser_record_control: None,
            next_id: 0,
            current: None,
            start: None,
            shown: None,
        }
    }
}

impl AudioState {
    /// What is left of the session goes with it, once [`App::stop_audio`] and
    /// [`App::cancel_recording`] have ended what ran. Those are the user's own stop, too.
    pub(super) fn reset_session(&mut self) {
        let Self {
            leave_asked,
            leaving_anyway,
            shown,
            // Ended before.
            current: _,
            start: _,
            take: _,
            record_start: _,
            // The word to stop is still in them: they go once the page has it
            // (`App::take_os_requests`).
            browser_control: _,
            browser_record_control: _,
            // Settings, and what they come to on this system.
            setting: _,
            player: _,
            speed: _,
            recorder_setting: _,
            recorder: _,
            // What this machine or browser is and can do.
            ssh: _,
            dir: _,
            browser: _,
            browser_record_supported: _,
            // Counts on, so that nothing late is taken for the next sound's.
            next_id: _,
        } = self;
        *leave_asked = None;
        *leaving_anyway = false;
        *shown = None;
    }
}

/// Hand-written: the setting can name the user's files, and the sound's room and
/// message are ids.
impl fmt::Debug for AudioState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioState")
            .field("auto", &audio::is_auto(&self.setting))
            .field("player", &self.player)
            .field("speed", &self.speed)
            .field("recorder_auto", &audio::is_auto(&self.recorder_setting))
            .field("recorder", &self.recorder)
            .field("recording", &self.take)
            .field("leave_asked", &self.leave_asked.is_some())
            .field("leaving_anyway", &self.leaving_anyway)
            .field("record_start", &self.record_start.is_some())
            .field("ssh", &self.ssh)
            .field("dir", &self.dir.is_some())
            .field("browser", &self.browser)
            .field(
                "browser_control",
                &self.browser_control.as_ref().map(|(id, _)| id),
            )
            .field("current", &self.current)
            .field("start", &self.start)
            .finish_non_exhaustive()
    }
}

/// What the browser's bottom bar shows of the sound ([`App::playback_bar`]), read off
/// the one sound there is (`AudioState::current`), whichever plays it: the page's audio
/// element or a player here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackBar {
    pub voice: bool,
    pub view: AudioView,
    pub can_pause: bool,
    pub speed: Option<PlaybackSpeed>,
}

impl AudioState {
    /// For the app on this system: the settings, the player and the recorder they
    /// name, and whether this is a session over SSH, as `probes` find them.
    pub fn new(
        probes: &dyn crate::probes::Probes,
        setting: &str,
        recorder_setting: &str,
        speed: PlaybackSpeed,
    ) -> Self {
        let ssh = probes.ssh();
        Self {
            setting: setting.to_owned(),
            player: probes.player(setting),
            speed,
            recorder_setting: recorder_setting.to_owned(),
            recorder: probes.recorder(recorder_setting, ssh),
            ssh,
            ..Self::default()
        }
    }

    /// What the settings show: `auto: mpv`, `auto: none found`, or the command.
    pub fn setting_text(&self) -> String {
        if audio::is_auto(&self.setting) {
            return match &self.player {
                Ok(player) => format!("auto: {}", player.name()),
                Err(_) => "auto: none found".to_owned(),
            };
        }
        let command = crate::text::sanitize_line(self.setting.trim());
        match &self.player {
            Ok(_) => command,
            Err(_) => format!("{command} (not found)"),
        }
    }

    /// Playing is possible here (an account aside): the browser's page plays, or a
    /// player on this machine.
    pub(crate) fn offered(&self) -> bool {
        self.browser.is_some() || (!self.ssh && self.player.is_ok())
    }

    /// What the composer chip shows for a waiting voice note that is playing.
    pub(crate) fn playing_draft(&self, key: &super::voice::DraftKey) -> Option<AudioView> {
        self.current
            .as_ref()
            .filter(|sound| sound.is_draft(key))
            .map(|sound| sound.view(None))
    }

    pub(super) fn is_draft_playing(&self, key: &super::voice::DraftKey) -> bool {
        self.current
            .as_ref()
            .is_some_and(|sound| sound.is_draft(key))
    }

    pub(crate) fn is_draft_playing_in(&self, scope: Option<&Scope>) -> bool {
        let Some(scope) = scope else {
            return false;
        };
        self.current
            .as_ref()
            .is_some_and(|sound| sound.draft_scope() == Some(scope))
    }

    /// Whether `message` of the room `room_id` is the sound.
    fn is(&self, room_id: &str, message: &Message) -> bool {
        self.current
            .as_ref()
            .is_some_and(|sound| sound.room_id == room_id && sound.belongs_to(message))
    }

    fn playing(&self) -> Option<&Playing> {
        match &self.current.as_ref()?.phase {
            Phase::Playing(playing) => Some(playing),
            Phase::Loading => None,
        }
    }

    /// The whole seconds and the pause shown, while it plays.
    fn shown_now(&self) -> Option<(u64, bool)> {
        match self.current.as_ref()?.view(None) {
            AudioView::Playing {
                position, paused, ..
            } => Some((position.as_secs(), paused)),
            AudioView::Loading => None,
        }
    }
}

impl App {
    /// What the browser's bottom bar shows of the sound while there is one: a voice
    /// message or other audio, where it is, and whether a tap pauses it (else it stops).
    pub(crate) fn playback_bar(&self) -> Option<PlaybackBar> {
        let sound = self.audio.current.as_ref()?;
        let can_pause = matches!(&sound.phase, Phase::Playing(p) if p.controllable);
        // What the message says of its length, until the player knows it.
        let meta = match &sound.source {
            SoundSource::Draft { .. } => None,
            SoundSource::Message { .. } => {
                let open_matches = self
                    .open_index()
                    .and_then(|i| self.rooms.get(i))
                    .is_some_and(|r| r.id == sound.room_id);
                self.rooms
                    .iter()
                    .find(|r| r.id == sound.room_id)
                    .and_then(|r| {
                        r.messages
                            .iter()
                            .rposition(|m| sound.belongs_to(m))
                            .map(|i| &r.messages[i])
                    })
                    .or_else(|| {
                        open_matches
                            .then_some(self.threads.open.as_ref())
                            .flatten()
                            .and_then(|t| {
                                t.room_messages()
                                    .iter()
                                    .rposition(|m| sound.belongs_to(m))
                                    .map(|i| &t.room_messages()[i])
                            })
                    })
                    .and_then(|m| m.file.as_ref())
                    .and_then(|f| f.audio.as_deref())
            }
        };
        Some(PlaybackBar {
            voice: sound.voice,
            view: sound.view(meta),
            can_pause,
            speed: self.audio_bar_speed(),
        })
    }

    /// A click or tap on the bottom bar's playback item: pauses or goes on where the
    /// sound can be paused (in the browser through its control channel, as
    /// `OsRequest::AudioControl`), else stops it (also while it loads).
    pub(super) fn click_status_playback(&mut self) {
        if self.audio.current.is_none() {
            return;
        }
        if let Some(playing) = self.audio.playing()
            && playing.controllable
        {
            let _ = playing.control.send(Control::TogglePause);
        } else {
            self.stop_audio();
        }
    }

    /// Where the copies of sounds go (the event loop has swept away what an earlier
    /// run left there).
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn set_audio_dir(&mut self, dir: PathBuf) {
        self.audio.dir = Some(dir);
    }

    /// A player for the event loop to start.
    #[cfg(any(not(target_family = "wasm"), test))]
    pub(crate) fn take_audio_start(&mut self) -> Option<audio::Request> {
        self.audio.start.take()
    }

    /// What `x` and `Space` would do now, for the palette, the menu and the hints.
    /// For the doctor: what the setting comes to, without the command itself.
    pub(super) fn audio_found(&self) -> crate::doctor::Audio {
        crate::doctor::Audio::from_choice(&self.audio.player)
    }

    pub(crate) fn audio_caps(&self) -> AudioCaps {
        self.audio_caps_for(self.timeline.selected)
    }

    /// Same as [`Self::audio_caps`] for a specific message selection (used by the command
    /// palette so PlayAudio's selected-message check obeys palette selection eligibility).
    pub(crate) fn audio_caps_for(&self, index: Option<usize>) -> AudioCaps {
        if !Action::PlayAudio.available_on(self.platform) {
            return AudioCaps::default();
        }
        let room_id = self.room_id();
        let selected = index
            .and_then(|index| self.messages().get(index))
            .filter(|message| message.is_sound());
        let is_it = selected.is_some_and(|message| {
            room_id
                .as_deref()
                .is_some_and(|room_id| self.audio.is(room_id, message))
        });
        let playing = self.audio.playing();
        AudioCaps {
            active: self.audio.current.is_some(),
            can_play: selected.is_some() && !self.is_demo() && self.audio.offered(),
            selected: is_it,
            can_pause: is_it && playing.is_some_and(|playing| playing.controllable),
            paused: playing.is_some_and(|playing| playing.reported.paused),
            speed: self.audio.speed,
            play_refused: self.audio_play_refused(),
            speed_refused: self.audio_speed_refused(),
        }
    }

    /// True while a voice or audio message is loading or playing.
    pub(super) fn audio_active(&self) -> bool {
        self.audio.current.is_some()
    }

    /// The message of `room` that the sound belongs to, and what it shows there.
    pub(crate) fn audio_in(&self, room: &Room) -> Option<(usize, AudioView)> {
        let sound = self
            .audio
            .current
            .as_ref()
            .filter(|sound| sound.room_id == room.id)?;
        let at = room
            .messages
            .iter()
            .rposition(|message| sound.belongs_to(message))?;
        let meta = room.messages[at].file.as_ref()?.audio.as_deref();
        Some((at, sound.view(meta)))
    }

    /// `x`: plays the selected voice or audio message, or stops it if it is what plays
    /// (or loads). With no such message selected, it stops what plays.
    pub(super) fn play_audio(&mut self) {
        let Some(room_id) = self.room_id() else {
            return;
        };
        let selected = self
            .timeline
            .selected
            .and_then(|index| self.messages().get(index))
            .filter(|message| message.is_sound())
            .map(|message| (self.audio.is(&room_id, message), message.clone()));
        match selected {
            Some((true, _)) => self.stop_audio(),
            Some((false, message)) => self.start_audio(room_id, message),
            None if self.audio.current.is_some() => self.stop_audio(),
            None => self.show_toast("Select a voice or audio message to play it"),
        }
    }

    fn start_audio(&mut self, room_id: String, message: Message) {
        let event = message.event_id().map(str::to_owned);
        let Some(file) = message.file else {
            return;
        };
        let voice = file.kind == MediaKind::Voice;
        let stated = file
            .audio
            .as_ref()
            .and_then(|meta| meta.mime.as_deref())
            .and_then(Format::of);
        if self.is_demo() {
            self.show_toast("The demo has no account to play audio with");
            return;
        }
        if !self.worker_live() {
            self.show_toast("Not connected; cannot play audio right now");
            return;
        }
        if self.audio.take.is_some() {
            self.show_toast("Stop the recording before playing a sound");
            return;
        }
        let save = self
            .keymap
            .label_in(Context::Timeline, Action::Save)
            .or_else(|| self.keymap.label_for(Action::Save))
            .unwrap_or("Saving")
            .to_owned();
        let browser = self.audio.browser;
        match browser {
            // The browser says beforehand what it cannot play: such a file is not
            // fetched.
            Some(formats) => {
                if let Some(format) = stated.filter(|format| !formats.can(*format)) {
                    self.show_toast(cannot_play(format));
                    return;
                }
            }
            // A browser without an audio element (the page found none at its start).
            None if self.platform.is_browser() => {
                self.show_toast("This browser cannot play audio here; use Download original");
                return;
            }
            None => {
                if self.audio.ssh {
                    self.show_toast(format!(
                        "Audio plays on the machine matrix-rat runs on: {save} saves the file instead"
                    ));
                    return;
                }
                if let Some(why) = self.audio.player.as_ref().err().copied() {
                    self.show_toast(why.message());
                    return;
                }
            }
        }
        if let Some(size) = file.size.filter(|size| *size > audio::MAX_FILE) {
            self.show_toast(format!(
                "{} is {}, too large to play here: {save} saves it",
                file.name,
                // Rounded up: over the limit, never read as it.
                human_size_up(size)
            ));
            return;
        }
        // The browser has no folder: the bytes come to it.
        let dir = match (browser, self.audio.dir.clone()) {
            (Some(_), _) => None,
            (None, Some(dir)) => Some(dir),
            (None, None) => {
                self.show_toast("Audio cannot be played here");
                return;
            }
        };
        // One playable medium at a time.
        self.drop_video();
        self.gallery_behind = None;
        self.stop_audio();
        self.audio.next_id += 1;
        let id = self.audio.next_id;
        self.audio.current = Some(Sound {
            id,
            room_id,
            source: SoundSource::Message {
                event,
                message_id: message.id,
                key: file.key.clone(),
            },
            phase: Phase::Loading,
            stated,
            voice,
        });
        if browser.is_some() {
            // Now, inside the key or tap that started it: the page may play it once
            // its bytes are there. What stopped the last one goes first.
            self.drain_audio_controls();
            self.os_requests.push(OsRequest::UnlockAudio { voice });
        }
        self.send_matrix(MatrixCmd::FetchAudio { id, file, dir });
        self.dirty = true;
    }

    /// Stops what plays, or gives up its download; nothing if nothing plays.
    pub(crate) fn stop_audio(&mut self) {
        // A player not started yet: its file goes with it.
        self.audio.start = None;
        let Some(sound) = self.audio.current.take() else {
            return;
        };
        match sound.phase {
            Phase::Loading => {
                self.send_matrix(MatrixCmd::CancelAudio);
                self.release_browser_audio();
            }
            // The player's task kills it (also if it has gone already).
            Phase::Playing(playing) => {
                let _ = playing.control.send(Control::Stop);
            }
        }
        self.audio.shown = None;
        self.dirty = true;
    }

    /// Whether a sound's file is on its way (`Esc` gives it up).
    pub(super) fn audio_loading(&self) -> bool {
        self.audio
            .current
            .as_ref()
            .is_some_and(|sound| matches!(sound.phase, Phase::Loading))
    }

    /// `Space` and the arrows on the message that plays: pause, go on, move (mpv). On
    /// anything else these keys do nothing, as they did before.
    pub(super) fn control_audio(&mut self, control: Control) {
        if !self.audio_caps().selected {
            return;
        }
        let Some(playing) = self.audio.playing() else {
            return;
        };
        if playing.controllable {
            let _ = playing.control.send(control);
            return;
        }
        // The browser's element answers in a moment (and a browser without one plays
        // nothing, so has nothing to pause).
        if self.audio.browser.is_some() || self.platform.is_browser() {
            return;
        }
        // mpv may not have opened its socket yet; any other player cannot do it.
        let mpv = self.audio.player.as_ref().is_ok_and(Player::controllable);
        if !mpv {
            self.show_toast("Pause and seek need mpv as the audio player");
        }
    }

    /// The worker has stopped: a sound that it was fetching does not come any more.
    pub(super) fn no_audio_comes(&mut self) {
        let sound = self.audio.current.as_ref();
        let loading = sound.filter(|sound| matches!(sound.phase, Phase::Loading));
        if let Some(id) = loading.map(|sound| sound.id) {
            self.on_audio_fetched(id, Err(STOPPED.to_owned()));
        }
    }

    pub(super) fn on_audio_fetched(&mut self, id: u64, result: Result<Fetched, String>) {
        let wanted = self
            .audio
            .current
            .as_ref()
            .is_some_and(|sound| sound.id == id && matches!(sound.phase, Phase::Loading));
        if !wanted {
            // Given up meanwhile: the file goes with the answer.
            return;
        }
        self.dirty = true;
        let file = match result {
            Ok(Fetched::File(file)) => file,
            Ok(Fetched::Bytes(bytes)) => {
                self.play_in_browser(id, bytes);
                return;
            }
            Err(why) => {
                self.audio.current = None;
                self.release_browser_audio();
                self.show_toast(format!("Could not play it: {why}"));
                return;
            }
        };
        let Ok(player) = self.audio.player.clone() else {
            self.audio.current = None;
            self.release_browser_audio();
            return;
        };
        let (control, receiver) = unbounded_channel();
        let started_speed = player.applied_speed(self.audio.speed);
        if let Some(sound) = &mut self.audio.current {
            sound.phase = Phase::Playing(Playing {
                control,
                started: Instant::now(),
                started_speed,
                controllable: false,
                reported: Reported::default(),
            });
        }
        self.audio.start = Some(audio::Request {
            id,
            player,
            file: Arc::new(file),
            // Named by the shell, which starts the player.
            socket: None,
            speed: self.audio.speed,
            control: receiver,
        });
    }

    /// What a player (or the browser's audio element) says about the sound it plays.
    pub fn on_audio(&mut self, update: PlayerUpdate) {
        let Some(Sound {
            phase: Phase::Playing(playing),
            ..
        }) = self
            .audio
            .current
            .as_mut()
            .filter(|sound| sound.id == update.id)
        else {
            return;
        };
        match update.event {
            PlayerEvent::Controllable => {
                playing.controllable = true;
                self.dirty = true;
            }
            PlayerEvent::State(reported) => {
                playing.reported = reported;
                self.note_audio_shown();
            }
            PlayerEvent::Ended(end) => {
                let was_draft = self
                    .audio
                    .current
                    .as_ref()
                    .is_some_and(|sound| matches!(sound.source, SoundSource::Draft { .. }));
                self.audio.current = None;
                self.audio.shown = None;
                self.dirty = true;
                match end {
                    End::Failed if was_draft && self.audio.browser.is_some() => {
                        self.show_toast("Could not play back the recorded voice message");
                    }
                    End::Failed if self.audio.browser.is_some() => {
                        self.show_toast(
                            "This browser could not play this file; use Download original",
                        );
                    }
                    End::Failed => self.show_toast("The player could not play this file"),
                    End::Refused => {
                        self.show_toast("The browser did not let the sound start: try again");
                    }
                    End::Finished | End::Stopped => {}
                }
            }
        }
    }

    /// A redraw when what is shown of the position changed.
    fn note_audio_shown(&mut self) {
        let shown = self.audio.shown_now();
        if shown != self.audio.shown {
            self.audio.shown = shown;
            self.dirty = true;
        }
    }

    /// On every tick: a sound whose room (or waiting voice note) is not open any more
    /// stops; one that plays is redrawn when its second changes.
    pub(super) fn audio_tick(&mut self) {
        let Some(sound) = &self.audio.current else {
            return;
        };
        let still_here = match &sound.source {
            SoundSource::Message { .. } => {
                self.room_id().as_deref() == Some(sound.room_id.as_str())
            }
            SoundSource::Draft { scope, key, .. } => {
                self.attach_scope().as_ref() == Some(scope)
                    && self
                        .attach
                        .files(Some(scope))
                        .iter()
                        .any(|file| key.matches_source(&file.source))
            }
        };
        if !still_here || self.sound_deleted() {
            self.stop_audio();
            return;
        }
        self.note_audio_shown();
    }

    /// Whether the message the sound belongs to was deleted while it plays (its file is
    /// gone with it, so it is found by its id or its event).
    fn sound_deleted(&self) -> bool {
        let Some(Sound {
            room_id,
            source: SoundSource::Message {
                message_id, event, ..
            },
            ..
        }) = &self.audio.current
        else {
            return false;
        };
        let same = |message: &&Message| {
            message.id == *message_id
                || event
                    .as_deref()
                    .is_some_and(|event| message.event_id() == Some(event))
        };
        self.rooms
            .iter()
            .filter(|room| room.id == *room_id)
            .flat_map(|room| room.messages.iter())
            .chain(self.messages().iter())
            .filter(same)
            .any(|message| message.kind == MsgKind::Redacted)
    }

    /// Enter on the audio player row: the setting is kept, and looked up at once.
    pub(super) fn set_audio_player(&mut self, text: &str) {
        let setting = if audio::is_auto(text) {
            "auto".to_owned()
        } else {
            text.trim().to_owned()
        };
        self.audio.player = self.probes.player(&setting);
        self.audio.setting = setting.clone();
        self.save_setting("audio_player", setting);
        // What plays goes on with the player it has.
        let said = match &self.audio.player {
            Ok(player) => format!("Voice and audio play with {}", player.name()),
            Err(why) => why.message().to_owned(),
        };
        self.show_toast(said);
    }

    /// For tests: a voice message (or other audio, `voice` false) of the open room plays
    /// in the browser's page, its element `at` into it of `length`: the way `x` gets
    /// there once the bytes came (`play_in_browser`, then the element's answers through
    /// `on_audio`), without a worker to fetch them. No message of the room is it, so the
    /// timeline is drawn as it was. Its id; what was asked of the page is left for the
    /// test to take.
    #[cfg(test)]
    pub(crate) fn play_test_sound_in_browser(
        &mut self,
        voice: bool,
        at: Duration,
        length: Duration,
    ) -> u64 {
        self.audio.browser.get_or_insert(Formats::ALL);
        self.stop_audio();
        self.audio.next_id += 1;
        let id = self.audio.next_id;
        self.audio.current = Some(Sound {
            id,
            room_id: self.room_id().expect("an open room for a test sound"),
            source: SoundSource::Message {
                message_id: "test-sound".to_owned(),
                event: None,
                key: "mxc://example.org/test-sound".to_owned(),
            },
            phase: Phase::Loading,
            stated: None,
            voice,
        });
        // The start of an Ogg/Opus file, as Element's voice messages are.
        let mut bytes = b"OggS\0\x02".to_vec();
        bytes.resize(28, 0);
        bytes.extend_from_slice(b"OpusHead\x01\x01");
        self.play_in_browser(id, bytes);
        let reported = Reported {
            position: Some(at),
            paused: false,
            length: Some(length),
        };
        for event in [PlayerEvent::Controllable, PlayerEvent::State(reported)] {
            self.on_audio(PlayerUpdate { id, event });
        }
        id
    }

    /// For tests: a player that is never started (the test takes its request).
    #[cfg(test)]
    pub(super) fn set_test_player(&mut self, kind: audio::Kind, dir: PathBuf) {
        self.audio.player = Ok(Player::for_test(PathBuf::from("/nonexistent/player"), kind));
        self.audio.dir = Some(dir);
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(AudioState {
    setting,
    player,
    speed,
    recorder_setting,
    recorder,
    take,
    leave_asked,
    leaving_anyway,
    record_start,
    ssh,
    dir,
    browser,
    browser_control,
    browser_record_supported,
    browser_record_control,
    next_id,
    current,
    start,
    shown,
});

#[cfg(test)]
mod tests;
