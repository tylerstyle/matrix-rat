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

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::attach::Scope;
use super::worker_restart::STOPPED;
use super::{App, OsRequest};
use crate::action::Action;
use crate::audio::recorder::{NoRecorder, Recorder};
use crate::audio::{
    self, Control, End, Fetched, Format, Formats, NoPlayer, PlaybackSpeed, Player, PlayerEvent,
    PlayerUpdate, Reported, SpeedSupport,
};
use crate::images::human_size_up;
use crate::keymap::Context;
use crate::matrix::MatrixCmd;
use crate::model::{AudioMeta, MediaKind, Message, MsgKind, Room};
use crate::palette::AudioCaps;
use crate::time::Instant;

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
    /// When leaving (quit, or a reload of the page) was last held up because it would
    /// lose a voice message recorded here (see `voice.rs`).
    pub(super) leave_asked: Option<(crate::recovery::Leave, Instant)>,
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

/// What plays: a voice or audio message in the timeline, or a recorded voice note
/// waiting in the composer.
enum SoundSource {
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
        key: super::voice::DraftKey,
        duration: Duration,
    },
}

/// The sound: for which message or waiting voice note, and how far it got.
struct Sound {
    /// Answers about another are dropped.
    id: u64,
    room_id: String,
    source: SoundSource,
    phase: Phase,
    /// The kind of file the message says it is (for the browser, which may not play it).
    stated: Option<Format>,
    /// A voice message, not other audio (the browser's lock screen says which).
    voice: bool,
}

impl Sound {
    /// Whether `message` is the one this sound belongs to.
    fn belongs_to(&self, message: &Message) -> bool {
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
    fn is_draft(&self, key: &super::voice::DraftKey) -> bool {
        matches!(&self.source, SoundSource::Draft { key: k, .. } if k == key)
    }

    fn draft_scope(&self) -> Option<&Scope> {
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
enum Phase {
    /// The file is on its way.
    Loading,
    Playing(Playing),
}

#[derive(Debug)]
struct Playing {
    control: UnboundedSender<Control>,
    started: Instant,
    /// Playback speed in effect when this player process started (for non-controllable
    /// players like `ffplay` whose elapsed estimate scales with speed).
    started_speed: PlaybackSpeed,
    /// mpv answers on its socket: the position is its own, pause and seek work.
    controllable: bool,
    reported: Reported,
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

impl Sound {
    /// Where it is: mpv's word where mpv answers, else the time since the player
    /// started. `meta`: what the message says about the sound.
    fn view(&self, meta: Option<&AudioMeta>) -> AudioView {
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

/// What the toast says of a kind of file the browser cannot play.
fn cannot_play(format: Format) -> String {
    format!(
        "This browser can't play {}; use Download original",
        format.name()
    )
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

    /// Whether playback speed can be changed here, and how it applies.
    pub(crate) fn audio_speed_support(&self) -> SpeedSupport {
        if self.audio.browser.is_some() {
            SpeedSupport::Live
        } else if self.platform.is_browser() || self.audio.ssh {
            SpeedSupport::Unsupported
        } else {
            self.audio
                .player
                .as_ref()
                .map_or(SpeedSupport::Unsupported, Player::speed_support)
        }
    }

    /// Why playback speed is unavailable here (for greying in the palette, Settings,
    /// context menu and toasts), or `None` when supported (`mpv`, `ffplay`, or browser).
    pub(crate) fn audio_speed_refused(&self) -> Option<&'static str> {
        if self.audio.browser.is_some() {
            return None;
        }
        if self.platform.is_browser() {
            return Some("browser cannot play audio");
        }
        if self.audio.ssh {
            return Some("over SSH");
        }
        match &self.audio.player {
            Ok(player) => match player.speed_support() {
                SpeedSupport::Live | SpeedSupport::NextPlay => None,
                SpeedSupport::Unsupported => Some("needs mpv or ffplay"),
            },
            Err(NoPlayer::NoneFound) => Some("no audio player found"),
            Err(NoPlayer::BadCommand) => Some("audio player setting invalid"),
            Err(NoPlayer::Missing) => Some("audio player not found"),
        }
    }

    /// Playback speed shown as a clickable pill on the audio bar (`None` when the
    /// configured player does not support speed). While playing on a non-live player
    /// (e.g. `ffplay`, or native `mpv` whose control socket has not connected), shows
    /// the speed that is actually playing (`started_speed`) rather than the next-play
    /// setting.
    pub(crate) fn audio_bar_speed(&self) -> Option<PlaybackSpeed> {
        if self.audio_speed_refused().is_some() {
            return None;
        }
        if let Some(playing) = self.audio.playing() {
            let live_now = self.audio.browser.is_some()
                || (self.audio_speed_support() == SpeedSupport::Live && playing.controllable);
            if !live_now {
                return Some(playing.started_speed);
            }
        }
        Some(self.audio.speed)
    }

    /// Steps playback speed (`1` cycles `1× → 1.25× → 1.5× → 2× → 1×`, `-1` for Settings
    /// `←`), persists it as `audio_speed`, and applies it immediately to `mpv` / browser.
    pub(super) fn step_audio_speed(&mut self, delta: isize) {
        if let Some(why) = self.audio_speed_refused() {
            self.show_toast(format!("Playback speed unavailable: {why}"));
            return;
        }
        let next = self.audio.speed.step(delta);
        self.audio.speed = next;
        self.save_setting("audio_speed", next.name());
        self.dirty = true;
        let support = self.audio_speed_support();
        let playing = self.audio.playing();
        let is_playing = playing.is_some();
        let is_controllable = playing.is_some_and(|p| p.controllable);
        if support == SpeedSupport::Live
            && let Some(playing) = playing
        {
            let _ = playing.control.send(Control::SetSpeed(next));
            self.drain_audio_controls();
        }
        if matches!(self.modal, Some(crate::modal::Modal::Settings(_))) {
            return;
        }
        let pill_visible = self
            .hits
            .rect_of(crate::ui::hit::HitId::AudioSpeed)
            .is_some();
        match (support, is_playing) {
            (SpeedSupport::NextPlay, true) => {
                self.show_toast(format!(
                    "Playback speed: {} (from the next play with ffplay)",
                    next.label()
                ));
            }
            (SpeedSupport::Live, true) if self.audio.browser.is_none() && !is_controllable => {
                self.show_toast(format!(
                    "Playback speed: {} (from the next play)",
                    next.label()
                ));
            }
            // When the speed pill was drawn on the last frame (browser bottom bar or
            // visible inline row), it already updates in place — skipping the toast keeps
            // the bottom bar's pill clickable for consecutive taps in the browser.
            (SpeedSupport::Live, true) if pill_visible => {}
            _ => {
                self.show_toast(format!("Playback speed: {}", next.label()));
            }
        }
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

    /// The browser's page plays sounds itself (its audio element), the kinds in
    /// `formats` (what its `canPlayType` said). Once, at the page's start.
    pub fn set_audio_formats(&mut self, formats: Formats) {
        self.audio.browser = Some(formats);
    }

    /// What was sent on the browser's sound's control channel goes to the page, in
    /// order; the channel of a sound that is gone is let go. Before each request about a
    /// sound, so that one sound's last word comes before the next one's first.
    pub(super) fn drain_audio_controls(&mut self) {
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
    pub(super) fn play_voice_note(&mut self) {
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
    pub(super) fn play_voice_note_at(&mut self, index: usize) {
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
        data: super::voice::VoiceData,
        duration: Duration,
    ) {
        if self.audio.take.is_some() {
            self.show_toast("Stop the recording before playing a sound");
            return;
        }
        match data {
            super::voice::VoiceData::Bytes(bytes) => {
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
                let key = super::voice::DraftKey::Bytes(Arc::clone(&bytes));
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
            super::voice::VoiceData::File(file) => {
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
                let key = super::voice::DraftKey::Path(file.path().to_owned());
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
    pub(super) fn stop_draft_audio(&mut self) {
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
    pub(super) fn stop_draft_audio_for(&mut self, key: &super::voice::DraftKey) {
        if self.audio.is_draft_playing(key) {
            self.stop_audio();
        }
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

    /// In the browser: the sound its element was readied for (`OsRequest::UnlockAudio`)
    /// will not come, so it lets its silent clip and the lock screen's words go. Each way
    /// a loading sound ends without `OsRequest::PlayAudio` comes here; the terminal has
    /// nothing to let go.
    pub(super) fn release_browser_audio(&mut self) {
        if self.audio.browser.is_some() {
            // An earlier sound's last word first.
            self.drain_audio_controls();
            self.os_requests.push(OsRequest::ReleaseAudio);
        }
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

    /// The bytes of sound `id` arrived: the page plays them, unless they show a kind it
    /// cannot play (the bytes are believed over the sender's word).
    fn play_in_browser(&mut self, id: u64, bytes: Vec<u8>) {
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
mod tests {
    use std::sync::Arc;

    use matrix_sdk::ruma::events::room::MediaSource;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Pane;
    use crate::audio::{Kind, TempAudio};
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::matrix::{MatrixEvent, MatrixHandle, SyncStatus};
    use crate::model::{Attachment, ItemRef, MediaKind, RoomKind};

    /// A fresh empty folder for one test, removed at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            // Short: a socket's path in it must fit a socket's address.
            let path = std::env::temp_dir().join(format!(
                "mr-{name}-{}",
                crate::time::SystemTime::now()
                    .duration_since(crate::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
                    % 1_000_000_000
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// A voice message `id`, twelve seconds long, with a waveform if `waveform`.
    fn voice(id: &str, waveform: bool) -> Message {
        let address = format!("mxc://example.org/{id}");
        let meta = AudioMeta {
            duration: Some(Duration::from_secs(12)),
            waveform: if waveform {
                vec![
                    120, 340, 610, 900, 1024, 700, 450, 260, 520, 830, 990, 640, 300, 150, 380,
                    720, 940, 560, 240, 100, 330, 680, 870, 410,
                ]
            } else {
                Vec::new()
            },
            mime: Some("audio/ogg".to_owned()),
        };
        let bars = if waveform {
            format!("\n{}", audio::bars(&meta.waveform))
        } else {
            String::new()
        };
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "alice".to_owned(),
            time: "10:00".to_owned(),
            day: "Today".to_owned(),
            body: format!("🎤 {id}.ogg · 0:12 · 2.0 kB{bars}"),
            file: Some(Attachment {
                key: address.clone(),
                name: format!("{id}.ogg"),
                size: Some(2000),
                kind: MediaKind::Voice,
                source: Box::new(MediaSource::Plain(address.as_str().into())),
                audio: Some(Arc::new(meta)),
                mime: None,
                gif_loop: false,
            }),
            ..Message::default()
        }
    }

    fn text(id: &str, body: &str) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "bob".to_owned(),
            time: "10:01".to_owned(),
            day: "Today".to_owned(),
            body: body.to_owned(),
            ..Message::default()
        }
    }

    /// An app with an account (a fake worker), room Alpha showing `messages` and an
    /// empty room Beta, and an mpv that is never started.
    fn app_with(messages: Vec<Message>, dir: &Dir) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        let mut alpha = Room::new("!alpha", "Alpha", RoomKind::Room);
        alpha.messages = messages;
        app.rooms = vec![alpha, Room::new("!beta", "Beta", RoomKind::Room)];
        app.active = 0;
        app.focus = Pane::Timeline;
        app.timeline.reached_start = true;
        app.set_test_player(Kind::Mpv, dir.0.clone());
        (app, commands)
    }

    /// What was asked of the worker about sounds.
    fn asked(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if matches!(
                command,
                MatrixCmd::FetchAudio { .. } | MatrixCmd::CancelAudio
            ) {
                seen.push(command.describe());
            }
        }
        seen
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    /// The file arrives for sound `id`: the player is to be started. Its request, as
    /// the event loop would take it.
    fn fetched(app: &mut App, id: u64, dir: &Dir) -> audio::Request {
        let file = TempAudio::create(&dir.0, Some("audio/ogg"), b"OggS").unwrap();
        app.on_matrix(MatrixEvent::AudioFetched {
            id,
            result: Ok(Fetched::File(file)),
        });
        app.take_audio_start().expect("a player to start")
    }

    fn select(app: &mut App, index: usize) {
        app.focus = Pane::Timeline;
        app.timeline.selected = Some(index);
    }

    fn update(app: &mut App, id: u64, event: PlayerEvent) {
        app.on_audio(PlayerUpdate { id, event });
    }

    #[test]
    fn x_plays_and_x_again_stops() {
        let dir = Dir::new("toggle");
        let (mut app, mut commands) = app_with(vec![text("t", "hi"), voice("v1", true)], &dir);
        select(&mut app, 1);
        assert!(app.audio_caps().can_play);
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);
        assert!(app.audio_loading());
        assert!(app.audio_caps().selected);
        let room = app.rooms[0].clone();
        assert_eq!(app.audio_in(&room), Some((1, AudioView::Loading)));

        let mut request = fetched(&mut app, 1, &dir);
        assert_eq!(request.id, 1);
        assert_eq!(request.player.kind(), Kind::Mpv);
        // mpv's control socket is named by the shell, which starts it.
        assert!(request.socket.is_none());
        assert!(!app.audio_loading());
        assert!(matches!(
            app.audio_in(&room),
            Some((1, AudioView::Playing { length: Some(length), paused: false, .. }))
                if length == Duration::from_secs(12)
        ));

        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
        assert!(app.audio_in(&room).is_none());
        assert!(!app.audio_caps().active);
        // The player's last word about it changes nothing.
        update(&mut app, 1, PlayerEvent::Ended(End::Stopped));
        assert!(app.toast.is_none());
        assert!(asked(&mut commands).is_empty());
    }

    #[test]
    fn a_thread_shows_its_first_message_playing() {
        let dir = Dir::new("thread-root");
        let (mut app, mut commands) = app_with(vec![text("t", "hi"), voice("v1", true)], &dir);
        select(&mut app, 1);
        app.on_event(key(KeyCode::Char('x')));
        fetched(&mut app, 1, &dir);
        // The thread shows the message as its first, under another id.
        app.open_thread(1);
        assert!(app.thread_open());
        let room = app.rooms[0].clone();
        assert_ne!(room.messages[0].id, "v1");
        assert!(matches!(
            app.audio_in(&room),
            Some((0, AudioView::Playing { .. }))
        ));
        // `x` on it stops it instead of starting it again.
        select(&mut app, 0);
        assert!(app.audio_caps().selected);
        app.on_event(key(KeyCode::Char('x')));
        assert!(!app.audio_caps().active);
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);

        // The other way round: started in the thread, shown in the room.
        app.on_event(key(KeyCode::Char('x')));
        fetched(&mut app, 2, &dir);
        app.close_thread();
        assert!(!app.thread_open());
        let room = app.rooms[0].clone();
        assert!(matches!(
            app.audio_in(&room),
            Some((1, AudioView::Playing { .. }))
        ));
    }

    #[test]
    fn playing_another_stops_the_first() {
        let dir = Dir::new("another");
        let (mut app, mut commands) = app_with(vec![voice("v1", true), voice("v2", false)], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut first = fetched(&mut app, 1, &dir);
        select(&mut app, 1);
        app.perform(Action::PlayAudio);
        assert_eq!(first.control.try_recv(), Ok(Control::Stop));
        assert_eq!(
            asked(&mut commands),
            ["FetchAudio(sound 1)", "FetchAudio(sound 2)"]
        );
        // A download that is replaced is given up by the worker itself; a late answer
        // for the first is dropped, with its file.
        let late = TempAudio::create(&dir.0, None, b"x").unwrap();
        let late_path = late.path().to_owned();
        app.on_matrix(MatrixEvent::AudioFetched {
            id: 1,
            result: Ok(Fetched::File(late)),
        });
        assert!(app.take_audio_start().is_none());
        assert!(!late_path.exists());
        let room = app.rooms[0].clone();
        assert_eq!(app.audio_in(&room), Some((1, AudioView::Loading)));
        // And news of the first player is not about the second.
        update(&mut app, 1, PlayerEvent::Ended(End::Failed));
        assert!(app.toast.is_none());
        assert!(app.audio_loading());
    }

    #[test]
    fn a_download_is_given_up_by_x_esc_and_a_late_answer_is_dropped() {
        let dir = Dir::new("cancel");
        let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
        select(&mut app, 0);
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)", "CancelAudio"]);
        let late = TempAudio::create(&dir.0, None, b"x").unwrap();
        let path = late.path().to_owned();
        app.on_matrix(MatrixEvent::AudioFetched {
            id: 1,
            result: Ok(Fetched::File(late)),
        });
        assert!(app.take_audio_start().is_none());
        assert!(!path.exists(), "the file of a sound not wanted is removed");

        // Esc: the download is the first thing it steps back from; the message stays
        // selected.
        app.on_event(key(KeyCode::Char('x')));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 2)", "CancelAudio"]);
        assert_eq!(app.timeline.selected, Some(0));
        assert!(!app.audio_caps().active);

        // A download that fails says why, in our words.
        app.on_event(key(KeyCode::Char('x')));
        app.on_matrix(MatrixEvent::AudioFetched {
            id: 3,
            result: Err("the download failed".to_owned()),
        });
        assert_eq!(toast(&app), "Could not play it: the download failed");
        assert!(!app.audio_caps().active);
    }

    #[test]
    fn the_end_is_the_players_and_a_failure_is_said_in_our_words() {
        let dir = Dir::new("end");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        fetched(&mut app, 1, &dir);
        update(&mut app, 1, PlayerEvent::Ended(End::Finished));
        assert!(!app.audio_caps().active);
        assert!(app.toast.is_none());

        app.perform(Action::PlayAudio);
        fetched(&mut app, 2, &dir);
        update(&mut app, 2, PlayerEvent::Ended(End::Failed));
        assert!(!app.audio_caps().active);
        assert_eq!(toast(&app), "The player could not play this file");
    }

    #[test]
    fn leaving_the_room_or_closing_the_chat_stops_it_and_scrolling_does_not() {
        let dir = Dir::new("rooms");
        let (mut app, mut commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 1, &dir);
        // Selecting another message, scrolling, a popup, the tick: it goes on.
        select(&mut app, 1);
        app.perform(Action::PageUp);
        app.perform(Action::ToggleHelp);
        app.perform(Action::ToggleHelp);
        app.on_tick();
        assert!(request.control.try_recv().is_err());
        assert!(app.audio_caps().active);
        // `x` on a message that is not voice or audio stops it.
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));

        // Another room.
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 2, &dir);
        app.perform(Action::OpenRoom(1));
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
        assert!(!app.audio_caps().active);

        // The chat closed while it loads: the download is given up.
        app.perform(Action::OpenRoom(0));
        select(&mut app, 0);
        asked(&mut commands);
        app.perform(Action::PlayAudio);
        app.close_chat();
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 3)", "CancelAudio"]);

        // The room gone from the list (left, here or elsewhere): stopped on the tick.
        app.perform(Action::OpenRoom(0));
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 4, &dir);
        app.rooms.remove(0);
        app.active = 0;
        app.on_tick();
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
        assert!(!app.audio_caps().active);
    }

    #[test]
    fn quitting_logging_out_and_suspending_stop_it() {
        let dir = Dir::new("quit");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        for stop in [Action::Suspend, Action::Quit] {
            select(&mut app, 0);
            app.perform(Action::PlayAudio);
            let id = app.audio.next_id;
            let mut request = fetched(&mut app, id, &dir);
            app.perform(stop);
            // Quitting: the event loop stops it on the way out; the app going away
            // closes the channel, which stops it too.
            if stop == Action::Quit {
                assert!(app.should_quit);
                app.stop_audio();
            }
            assert_eq!(request.control.try_recv(), Ok(Control::Stop), "{stop:?}");
        }
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        let request = fetched(&mut app, id, &dir);
        app.reset_session();
        assert!(!app.audio_caps().active);
        // Nor is anything left of one that had ended by itself.
        app.audio.shown = Some((3, true));
        app.reset_session();
        assert_eq!(app.audio.shown, None);
        drop(app);
        let mut control = request.control;
        assert!(matches!(control.try_recv(), Ok(Control::Stop) | Err(_)));
    }

    #[test]
    fn suspending_from_the_picture_viewer_stops_it_too() {
        let dir = Dir::new("viewer");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        let mut request = fetched(&mut app, id, &dir);
        // The viewer handles its keys itself.
        app.on_viewer_key(
            crate::input::KeyCode::Char('z'),
            crate::input::KeyModifiers::CONTROL,
        );
        assert!(app.suspend_requested);
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    }

    #[test]
    fn pause_and_seek_on_the_message_that_plays_with_mpv() {
        let dir = Dir::new("pause");
        let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 1, &dir);
        // Before mpv answers on its socket nothing is sent, and nothing said.
        app.on_event(key(KeyCode::Char(' ')));
        assert!(request.control.try_recv().is_err());
        assert!(app.toast.is_none());
        update(&mut app, 1, PlayerEvent::Controllable);
        assert!(app.audio_caps().can_pause);
        app.on_event(key(KeyCode::Char(' ')));
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Right));
        let sent: Vec<Control> = std::iter::from_fn(|| request.control.try_recv().ok()).collect();
        assert_eq!(
            sent,
            [Control::TogglePause, Control::Seek(-5), Control::Seek(5)]
        );
        // What mpv says is what is shown.
        update(
            &mut app,
            1,
            PlayerEvent::State(Reported {
                position: Some(Duration::from_secs(5)),
                paused: true,
                length: Some(Duration::from_secs(13)),
            }),
        );
        assert!(app.audio_caps().paused);
        let room = app.rooms[0].clone();
        assert_eq!(
            app.audio_in(&room),
            Some((
                0,
                AudioView::Playing {
                    position: Duration::from_secs(5),
                    length: Some(Duration::from_secs(13)),
                    paused: true
                }
            ))
        );
        // On another message these keys do nothing, as before.
        select(&mut app, 1);
        app.on_event(key(KeyCode::Char(' ')));
        app.on_event(key(KeyCode::Left));
        assert!(request.control.try_recv().is_err());
        assert!(!app.audio_caps().can_pause);
    }

    #[test]
    fn other_players_have_no_pause_and_a_clock_for_the_position() {
        let dir = Dir::new("clock");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        app.set_test_player(Kind::PwPlay, dir.0.clone());
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 1, &dir);
        assert!(request.socket.is_none());
        app.on_event(key(KeyCode::Char(' ')));
        assert!(request.control.try_recv().is_err());
        assert_eq!(toast(&app), "Pause and seek need mpv as the audio player");
        assert!(!app.audio_caps().can_pause);
        let room = app.rooms[0].clone();
        let Some((
            0,
            AudioView::Playing {
                position,
                length,
                paused: false,
            },
        )) = app.audio_in(&room)
        else {
            panic!("not playing");
        };
        assert!(position < Duration::from_secs(5));
        assert_eq!(length, Some(Duration::from_secs(12)));
    }

    #[test]
    fn what_cannot_be_played_here_is_not_offered_and_says_why() {
        let dir = Dir::new("refusals");
        let large = || {
            let mut message = voice("big", false);
            message.file.as_mut().unwrap().size = Some(audio::MAX_FILE + 1);
            message
        };
        let (mut app, mut commands) = app_with(vec![voice("v1", true), large()], &dir);
        let menu_labels = |app: &mut App| -> Vec<String> {
            app.perform(Action::ContextMenu);
            let labels = match &app.modal {
                Some(crate::modal::Modal::Menu(menu)) => {
                    menu.items.iter().map(|item| item.label.clone()).collect()
                }
                _ => Vec::new(),
            };
            app.modal = None;
            labels
        };
        select(&mut app, 0);
        let labels = menu_labels(&mut app);
        assert!(labels.contains(&"Play audio".to_owned()), "{labels:?}");
        assert!(
            labels.contains(&"Play in system player".to_owned()),
            "{labels:?}"
        );

        // Over SSH.
        app.audio.ssh = true;
        select(&mut app, 0);
        assert!(!app.audio_caps().can_play);
        let labels = menu_labels(&mut app);
        assert!(
            !labels.contains(&"Play in system player".to_owned()),
            "{labels:?}"
        );
        assert_eq!(
            labels.iter().filter(|l| l.as_str() == "Play audio").count(),
            1
        );
        app.perform(Action::PlayAudio);
        assert_eq!(
            toast(&app),
            "Audio plays on the machine matrix-rat runs on: s saves the file instead"
        );
        app.audio.ssh = false;

        // No player.
        app.audio.player = Err(NoPlayer::NoneFound);
        assert!(!app.audio_caps().can_play);
        app.perform(Action::PlayAudio);
        assert_eq!(
            toast(&app),
            "No audio player found (mpv, ffplay, pw-play, paplay or aplay)"
        );
        app.set_test_player(Kind::Mpv, dir.0.clone());

        // Too large.
        select(&mut app, 1);
        app.perform(Action::PlayAudio);
        assert!(
            toast(&app).starts_with("big.ogg is 101 MB, too large to play here"),
            "{}",
            toast(&app)
        );
        assert!(asked(&mut commands).is_empty());

        // The demo has no account.
        app.matrix = None;
        select(&mut app, 0);
        assert!(!app.audio_caps().can_play);
        app.perform(Action::PlayAudio);
        assert_eq!(toast(&app), "The demo has no account to play audio with");

        // Nothing of the kind selected, nothing playing.
        app.timeline.selected = None;
        app.perform(Action::PlayAudio);
        assert_eq!(toast(&app), "Select a voice or audio message to play it");
        assert!(asked(&mut commands).is_empty());
    }

    #[test]
    fn a_click_on_the_mark_plays_and_stops() {
        let dir = Dir::new("click");
        let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let screen = format!("{}", terminal.backend());
        let row = screen
            .lines()
            .position(|line| line.contains("▶ 🎤"))
            .unwrap() as u16;
        let buffer = terminal.backend().buffer();
        let column = (0..buffer.area.width)
            .find(|x| buffer[(*x, row)].symbol() == "▶")
            .unwrap();
        let click = InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        });
        app.on_event(click.clone());
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)"]);
        assert_eq!(app.timeline.selected, Some(0));
        let mut request = fetched(&mut app, 1, &dir);
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let shown = format!("{}", terminal.backend());
        // The time since the player started; a slow machine may be past the first second.
        assert!(
            shown.contains("■ 0:0") && shown.contains("/ 0:12 1× · 🎤 v1.ogg"),
            "{shown}"
        );
        app.on_event(click);
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
    }

    /// Room Alpha with a voice message with a waveform, one without, and text; the first
    /// playing at 0:05 (as mpv says) and selected.
    fn playing_app(dir: &Dir) -> App {
        let (mut app, _commands) = app_with(
            vec![
                text("t1", "listen to this"),
                voice("waves", true),
                voice("plain", false),
                text("t2", "and this one has no waveform"),
            ],
            dir,
        );
        select(&mut app, 1);
        app.perform(Action::PlayAudio);
        // The request is dropped: nothing plays in a test.
        fetched(&mut app, 1, dir);
        update(&mut app, 1, PlayerEvent::Controllable);
        update(
            &mut app,
            1,
            PlayerEvent::State(Reported {
                position: Some(Duration::from_millis(5_400)),
                paused: false,
                length: None,
            }),
        );
        app
    }

    /// The palette pauses the message that was selected when it opened. While it was open, the
    /// message can have gone.
    #[test]
    fn the_palette_says_when_the_message_to_pause_is_gone() {
        let dir = Dir::new("palette-pause");
        let mut app = playing_app(&dir);
        for gone in [false, true] {
            app.toast = None;
            app.perform(Action::OpenPalette);
            for letter in "pause audio".chars() {
                app.on_event(key(KeyCode::Char(letter)));
            }
            if gone {
                app.rooms[0].messages.truncate(1);
            }
            app.after_a_pause();
            app.on_event(key(KeyCode::Enter));
            assert!(app.modal.is_none());
            let said = app.toast.as_ref().map(|(text, _)| text.as_str());
            assert_eq!(said, gone.then_some("That message is no longer available"));
        }
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    #[test]
    fn a_playing_voice_message_100x30() {
        let dir = Dir::new("snap-wide");
        let mut app = playing_app(&dir);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("■ 0:05 / 0:12 1× · 🎤 waves.ogg"), "{shown}");
        assert!(shown.contains("▶ 🎤 plain.ogg · 0:12 · 2.0 kB"), "{shown}");
        // The hints: stop, pause and the arrows.
        assert!(shown.contains("x stop"), "{shown}");
        assert!(shown.contains("Space pause"), "{shown}");
        assert!(shown.contains("←→ seek"), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn a_playing_voice_message_80x24() {
        let dir = Dir::new("snap-narrow");
        let mut app = playing_app(&dir);
        // The one without a waveform plays: its bar is in its first row.
        select(&mut app, 2);
        app.perform(Action::PlayAudio);
        fetched(&mut app, 2, &dir);
        update(&mut app, 2, PlayerEvent::Controllable);
        update(
            &mut app,
            2,
            PlayerEvent::State(Reported {
                position: Some(Duration::from_secs(3)),
                paused: true,
                length: None,
            }),
        );
        let shown = screen(&mut app, 80, 24);
        // The second of alice's messages in a row: drawn over, its dot stays.
        assert!(
            shown.contains("· ■ 0:03 / 0:12 1× paused ━━━━━━──"),
            "{shown}"
        );
        assert!(shown.contains("Space resume"), "{shown}");
        insta::assert_snapshot!(shown);
    }

    #[test]
    fn the_hint_offers_play_and_the_palette_stop() {
        let dir = Dir::new("hints");
        let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
        select(&mut app, 0);
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("x play"), "{shown}");
        // Over SSH, the open key (`v`, then `o`) plays it in the system's player as
        // before.
        app.audio.ssh = true;
        let shown = screen(&mut app, 100, 30);
        assert!(
            !shown.contains("x play") && shown.contains("v play"),
            "{shown}"
        );
        app.audio.ssh = false;

        app.perform(Action::PlayAudio);
        fetched(&mut app, 1, &dir);
        select(&mut app, 1);
        let context = app.palette_context();
        assert!(context.audio.active && !context.audio.can_play);
        let palette = crate::palette::Palette::open(context);
        let titles: Vec<&str> = palette
            .entries
            .iter()
            .filter(|entry| entry.target == crate::palette::Target::Action(Action::PlayAudio))
            .map(|entry| entry.title.as_str())
            .collect();
        assert_eq!(titles, ["Stop audio"]);
    }

    #[test]
    fn a_read_marker_stays_where_it_is_while_it_plays() {
        let dir = Dir::new("marker");
        let mut message = voice("v1", true);
        message.read_by = crate::model::ReadBy {
            readers: vec![crate::model::Reader {
                name: "Bob".to_owned(),
                time: "10:05".to_owned(),
                ..Default::default()
            }],
            total: 1,
        };
        let bars = audio::bars(
            &message
                .file
                .as_ref()
                .unwrap()
                .audio
                .as_ref()
                .unwrap()
                .waveform,
        );
        let (mut app, _commands) = app_with(vec![message], &dir);
        let marked = |shown: &str| {
            shown
                .lines()
                .find(|line| line.contains("✓ Bob"))
                .unwrap_or_else(|| panic!("no marker:\n{shown}"))
                .to_owned()
        };
        let idle = marked(&screen(&mut app, 100, 30));
        assert!(idle.contains(&bars), "{idle}");
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        fetched(&mut app, 1, &dir);
        update(&mut app, 1, PlayerEvent::Controllable);
        update(
            &mut app,
            1,
            PlayerEvent::State(Reported {
                position: Some(Duration::from_secs(6)),
                ..Reported::default()
            }),
        );
        let shown = screen(&mut app, 100, 30);
        assert!(shown.contains("■ 0:06 / 0:12"), "{shown}");
        // The waveform's row, drawn as it plays, with the marker where it was.
        let playing = marked(&shown);
        assert!(playing.contains(&bars), "{playing}");
        assert_eq!(playing.find("✓ Bob"), idle.find("✓ Bob"));
    }

    #[test]
    fn the_setting_names_a_command_of_the_users() {
        let dir = Dir::new("setting");
        let (mut app, _commands) = app_with(Vec::new(), &dir);
        let player = dir.0.join("my-player");
        std::fs::write(&player, "").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&player, std::fs::Permissions::from_mode(0o755)).unwrap();
        app.set_audio_player(&format!("{} --quiet", player.display()));
        assert_eq!(
            app.audio.setting_text(),
            format!("{} --quiet", player.display())
        );
        assert_eq!(toast(&app), "Voice and audio play with my-player");
        app.set_audio_player("no-such-player-anywhere-really");
        assert_eq!(
            app.audio.setting_text(),
            "no-such-player-anywhere-really (not found)"
        );
        assert_eq!(
            toast(&app),
            "The audio player named in the settings was not found"
        );
        app.set_audio_player("  ");
        assert_eq!(app.audio.setting, "auto");
    }

    /// As [`app_with`], in the browser: nothing to run there and no folder, the page
    /// plays what `formats` names (as the web shell sets it up).
    fn browser_with(
        messages: Vec<Message>,
        formats: Formats,
    ) -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.sync = Some(SyncStatus::Synced);
        let mut alpha = Room::new("!alpha", "Alpha", RoomKind::Room);
        alpha.messages = messages;
        app.rooms = vec![alpha, Room::new("!beta", "Beta", RoomKind::Room)];
        app.active = 0;
        app.focus = Pane::Timeline;
        app.timeline.reached_start = true;
        app.set_platform(crate::platform::Platform::Browser);
        app.set_audio_formats(formats);
        (app, commands)
    }

    /// What was asked of the page about sounds.
    fn page_asked(app: &mut App) -> Vec<OsRequest> {
        app.take_os_requests()
            .into_iter()
            .filter(|request| {
                matches!(
                    request,
                    OsRequest::UnlockAudio { .. }
                        | OsRequest::ReleaseAudio
                        | OsRequest::PlayAudio { .. }
                        | OsRequest::AudioControl { .. }
                )
            })
            .collect()
    }

    /// The sounds asked of the worker, and where each was to go.
    fn fetches(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(u64, Option<PathBuf>)> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if let MatrixCmd::FetchAudio { id, dir, .. } = command {
                seen.push((id, dir));
            }
        }
        seen
    }

    /// The start of an Ogg/Opus file, as Element's voice messages are.
    fn opus() -> Vec<u8> {
        let mut bytes = b"OggS\0\x02".to_vec();
        bytes.resize(28, 0);
        bytes.extend_from_slice(b"OpusHead\x01\x01");
        bytes
    }

    /// An audio message (not a voice message) `id` of the stated type.
    fn audio_of(id: &str, mime: Option<&str>) -> Message {
        let mut message = voice(id, false);
        let file = message.file.as_mut().unwrap();
        file.kind = MediaKind::Audio;
        file.audio = Some(Arc::new(AudioMeta {
            mime: mime.map(str::to_owned),
            ..AudioMeta::clone(file.audio.as_deref().unwrap())
        }));
        message
    }

    fn bytes_arrive(app: &mut App, id: u64, bytes: Vec<u8>) {
        app.on_matrix(MatrixEvent::AudioFetched {
            id,
            result: Ok(Fetched::Bytes(bytes)),
        });
    }

    fn stop(id: u64) -> OsRequest {
        OsRequest::AudioControl {
            id,
            control: Control::Stop,
        }
    }

    fn unlock(voice: bool) -> OsRequest {
        OsRequest::UnlockAudio { voice }
    }

    #[test]
    fn in_the_browser_the_tap_readies_the_page_and_the_bytes_play_there() {
        let (mut app, mut commands) =
            browser_with(vec![text("t", "hi"), voice("v1", true)], Formats::ALL);
        select(&mut app, 1);
        let caps = app.audio_caps();
        assert!(caps.can_play, "{caps:?}");
        app.on_event(key(KeyCode::Char('x')));
        // Inside the key's gesture the page readies its element; the bytes are fetched
        // without a folder.
        assert_eq!(page_asked(&mut app), [unlock(true)]);
        assert_eq!(fetches(&mut commands), [(1, None)]);
        assert!(app.audio_loading());

        bytes_arrive(&mut app, 1, opus());
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::PlayAudio {
                id: 1,
                bytes: opus(),
                mime: "audio/ogg",
                voice: true,
                speed: PlaybackSpeed::X1,
            }]
        );
        assert!(app.take_audio_start().is_none(), "no player is started");
        let room = app.rooms[0].clone();
        assert!(matches!(
            app.audio_in(&room),
            Some((1, AudioView::Playing { .. }))
        ));
        // Before the element answers, Space does nothing and says nothing.
        app.on_event(key(KeyCode::Char(' ')));
        assert!(page_asked(&mut app).is_empty());
        assert!(app.toast.is_none());

        // The element has it: pause and the seek keys go to the page.
        update(&mut app, 1, PlayerEvent::Controllable);
        assert!(app.audio_caps().can_pause);
        app.on_event(key(KeyCode::Char(' ')));
        app.on_event(key(KeyCode::Left));
        app.on_event(key(KeyCode::Right));
        let control = |control| OsRequest::AudioControl { id: 1, control };
        assert_eq!(
            page_asked(&mut app),
            [
                control(Control::TogglePause),
                control(Control::Seek(-5)),
                control(Control::Seek(5)),
            ]
        );
        // What the element says is what is shown.
        let secs = Duration::from_secs;
        update(
            &mut app,
            1,
            PlayerEvent::State(Reported {
                position: Some(secs(3)),
                paused: true,
                length: Some(secs(4)),
            }),
        );
        assert_eq!(
            app.audio_in(&room),
            Some((
                1,
                AudioView::Playing {
                    position: secs(3),
                    length: Some(secs(4)),
                    paused: true,
                }
            ))
        );
        assert!(app.audio_caps().paused);

        // `x` again stops it in the page; the element's last word changes nothing.
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(page_asked(&mut app), [stop(1)]);
        assert!(!app.audio_caps().active);
        update(&mut app, 1, PlayerEvent::Ended(End::Stopped));
        assert!(app.toast.is_none());
        assert!(page_asked(&mut app).is_empty());
        assert!(fetches(&mut commands).is_empty());
    }

    #[test]
    fn in_the_browser_a_kind_it_cannot_play_is_not_fetched_and_says_why() {
        let no_opus = Formats::ALL.with(Format::OggOpus, false);
        let (mut app, mut commands) = browser_with(
            vec![
                voice("v1", true),
                audio_of("unstated", None),
                audio_of("song", Some("audio/mpeg")),
                audio_of("odd", Some("audio/x-odd")),
            ],
            no_opus,
        );
        let said = "This browser can't play Ogg/Opus; use Download original";
        // Said to be Ogg/Opus: not even fetched.
        select(&mut app, 0);
        assert!(app.audio_caps().can_play, "a tap says why");
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(toast(&app), said);
        assert!(page_asked(&mut app).is_empty());
        assert!(fetches(&mut commands).is_empty());
        assert!(!app.audio_caps().active);

        // Of no stated type: fetched, and its bytes show what it is.
        app.toast = None;
        select(&mut app, 1);
        app.on_event(key(KeyCode::Char('x')));
        assert_eq!(page_asked(&mut app), [unlock(false)]);
        assert_eq!(fetches(&mut commands), [(1, None)]);
        bytes_arrive(&mut app, 1, opus());
        assert_eq!(toast(&app), said);
        // The element readied for it lets go again.
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert!(!app.audio_caps().active);

        // What it plays plays, as the type its bytes show.
        app.toast = None;
        select(&mut app, 2);
        app.perform(Action::PlayAudio);
        page_asked(&mut app);
        bytes_arrive(&mut app, 2, b"ID3\x04 an mp3".to_vec());
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::PlayAudio {
                id: 2,
                bytes: b"ID3\x04 an mp3".to_vec(),
                mime: "audio/mpeg",
                voice: false,
                speed: PlaybackSpeed::X1,
            }]
        );
        assert!(app.toast.is_none());

        // A type of no known kind, and bytes that show none: the page is left to look.
        select(&mut app, 3);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [stop(2), unlock(false)]);
        bytes_arrive(&mut app, 3, b"something".to_vec());
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::PlayAudio {
                id: 3,
                bytes: b"something".to_vec(),
                mime: "",
                voice: false,
                speed: PlaybackSpeed::X1,
            }]
        );
    }

    #[test]
    fn in_the_browser_the_first_sounds_stop_comes_before_the_next_ones_start() {
        let (mut app, _commands) =
            browser_with(vec![voice("v1", true), voice("v2", false)], Formats::ALL);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        bytes_arrive(&mut app, 1, opus());
        assert_eq!(page_asked(&mut app).len(), 2);
        select(&mut app, 1);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [stop(1), unlock(true)]);
        // A late answer for the first is dropped.
        bytes_arrive(&mut app, 1, opus());
        assert!(page_asked(&mut app).is_empty());
        bytes_arrive(&mut app, 2, opus());
        assert!(matches!(
            page_asked(&mut app).as_slice(),
            [OsRequest::PlayAudio { id: 2, .. }]
        ));
        // News of the first is not about the second.
        update(&mut app, 1, PlayerEvent::Ended(End::Failed));
        assert!(app.toast.is_none());
        assert!(app.audio_caps().active);

        // What is sent on the sound's channel (as the browser's status bar does)
        // reaches the page too.
        let Some(Sound {
            phase: Phase::Playing(playing),
            ..
        }) = &app.audio.current
        else {
            panic!("not playing");
        };
        playing.control.send(Control::TogglePause).unwrap();
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::AudioControl {
                id: 2,
                control: Control::TogglePause,
            }]
        );
    }

    #[test]
    fn in_the_browser_endings_say_why_and_logging_out_stops_it() {
        let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        fn play(app: &mut App) -> u64 {
            select(app, 0);
            app.perform(Action::PlayAudio);
            let id = app.audio.next_id;
            bytes_arrive(app, id, opus());
            page_asked(app);
            id
        }
        let id = play(&mut app);
        update(&mut app, id, PlayerEvent::Ended(End::Finished));
        assert!(!app.audio_caps().active);
        assert!(app.toast.is_none());

        let id = play(&mut app);
        update(&mut app, id, PlayerEvent::Ended(End::Failed));
        assert!(!app.audio_caps().active);
        assert_eq!(
            toast(&app),
            "This browser could not play this file; use Download original"
        );

        let id = play(&mut app);
        update(&mut app, id, PlayerEvent::Ended(End::Refused));
        assert_eq!(
            toast(&app),
            "The browser did not let the sound start: try again"
        );

        // Logging out: the page stops it.
        let id = play(&mut app);
        app.reset_session();
        assert_eq!(page_asked(&mut app), [stop(id)]);
        assert!(!app.audio_caps().active);
    }

    /// The page may not have had its turn since it was last asked for something: it stops the
    /// session's sound, and begins none of it.
    #[test]
    fn in_the_browser_a_session_that_ends_leaves_no_sound_to_play() {
        type Asked = fn(&mut App);
        let tapped: Asked = |_| {};
        let come: Asked = |app| {
            assert_eq!(page_asked(app), [unlock(true)]);
            bytes_arrive(app, 1, opus());
        };
        let plays: Asked = |app| {
            bytes_arrive(app, 1, opus());
            page_asked(app);
            update(app, 1, PlayerEvent::Controllable);
            app.on_event(key(KeyCode::Char(' ')));
        };
        let let_go = OsRequest::ReleaseAudio;
        for (asked, then) in [
            (tapped, vec![let_go.clone()]),
            // The element was readied for it and plays nothing that could be stopped.
            (come, vec![let_go, stop(1)]),
            (plays, vec![stop(1)]),
        ] {
            let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
            select(&mut app, 0);
            app.perform(Action::PlayAudio);
            asked(&mut app);
            app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            assert_eq!(page_asked(&mut app), then);
        }
    }

    #[test]
    fn in_the_browser_a_sound_that_does_not_come_lets_the_element_go() {
        let no_opus = Formats::ALL.with(Format::OggOpus, false);
        let (mut app, mut commands) = browser_with(
            vec![
                voice("v1", true),
                voice("v2", false),
                audio_of("unstated", None),
            ],
            Formats::ALL,
        );
        let canceled = |commands: &mut UnboundedReceiver<MatrixCmd>| {
            asked(commands).iter().any(|asked| asked == "CancelAudio")
        };
        // Given up while it loads: `x` again, and `Esc`.
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [unlock(true)]);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert!(canceled(&mut commands));
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [unlock(true)]);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert!(canceled(&mut commands));
        assert!(!app.audio_caps().active);

        // Replaced while it loads: the element lets go before it is readied again.
        app.perform(Action::PlayAudio);
        page_asked(&mut app);
        select(&mut app, 1);
        app.perform(Action::PlayAudio);
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::ReleaseAudio, unlock(true)]
        );

        // Its download failed.
        let id = app.audio.next_id;
        app.on_matrix(MatrixEvent::AudioFetched {
            id,
            result: Err("the download failed".to_owned()),
        });
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert_eq!(toast(&app), "Could not play it: the download failed");
        assert!(!app.audio_caps().active);

        // Its bytes show a kind the page cannot play.
        app.audio.browser = Some(no_opus);
        select(&mut app, 2);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [unlock(false)]);
        let id = app.audio.next_id;
        bytes_arrive(&mut app, id, opus());
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert!(!app.audio_caps().active);

        // A sound that came is stopped as before, not let go of this way.
        app.audio.browser = Some(Formats::ALL);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        bytes_arrive(&mut app, id, opus());
        page_asked(&mut app);
        app.perform(Action::PlayAudio);
        assert_eq!(page_asked(&mut app), [stop(id)]);
    }

    #[test]
    fn in_the_terminal_a_sound_that_does_not_come_asks_nothing_of_a_page() {
        let dir = Dir::new("no-page");
        let (mut app, mut commands) = app_with(vec![voice("v1", true)], &dir);
        select(&mut app, 0);
        // Given up while it loads.
        app.perform(Action::PlayAudio);
        app.perform(Action::PlayAudio);
        assert_eq!(asked(&mut commands), ["FetchAudio(sound 1)", "CancelAudio"]);
        assert!(page_asked(&mut app).is_empty());
        // Its download failed.
        app.perform(Action::PlayAudio);
        app.on_matrix(MatrixEvent::AudioFetched {
            id: 2,
            result: Err("the download failed".to_owned()),
        });
        assert!(!app.audio_caps().active);
        assert!(page_asked(&mut app).is_empty());
        // Bytes (as for a page) where there is none: the sound ends, nothing is asked.
        app.perform(Action::PlayAudio);
        bytes_arrive(&mut app, 3, opus());
        assert!(!app.audio_caps().active);
        assert!(app.take_audio_start().is_none());
        assert!(page_asked(&mut app).is_empty());
    }

    #[test]
    fn a_browser_without_an_audio_element_names_no_player() {
        let (mut app, mut commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        // The page found no audio element at its start: it told the app of no formats.
        app.audio.browser = None;
        select(&mut app, 0);
        assert!(!app.audio_caps().can_play);
        app.perform(Action::PlayAudio);
        assert_eq!(
            toast(&app),
            "This browser cannot play audio here; use Download original"
        );
        assert!(fetches(&mut commands).is_empty());
        assert!(page_asked(&mut app).is_empty());
        assert!(!app.audio_caps().active);
        // Space on it says nothing of mpv either.
        app.toast = None;
        app.on_event(key(KeyCode::Char(' ')));
        assert!(app.toast.is_none());
    }

    #[test]
    fn in_the_browser_the_bottom_bars_playback_item_pauses_or_stops() {
        let (mut app, mut commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        assert_eq!(app.playback_bar(), None);
        // While it loads: the bar says so, and a tap gives it up (the page lets go).
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        page_asked(&mut app);
        assert_eq!(
            app.playback_bar(),
            Some(PlaybackBar {
                voice: true,
                view: AudioView::Loading,
                can_pause: false,
                speed: Some(PlaybackSpeed::X1),
            })
        );
        app.click_status_playback();
        assert_eq!(page_asked(&mut app), [OsRequest::ReleaseAudio]);
        assert!(asked(&mut commands).contains(&"CancelAudio".to_owned()));
        assert_eq!(app.playback_bar(), None);

        // Before the element answers it cannot be paused: a tap stops it.
        app.perform(Action::PlayAudio);
        let id = app.audio.next_id;
        bytes_arrive(&mut app, id, opus());
        page_asked(&mut app);
        assert!(app.playback_bar().is_some_and(|bar| !bar.can_pause));
        app.click_status_playback();
        assert_eq!(page_asked(&mut app), [stop(id)]);
        assert_eq!(app.playback_bar(), None);

        // Once it answers: a tap pauses it in the page, and the bar shows what the page
        // says. Other audio says so.
        let mut app = {
            let (app, _commands) =
                browser_with(vec![audio_of("song", Some("audio/mpeg"))], Formats::ALL);
            app
        };
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        bytes_arrive(&mut app, 1, b"ID3\x04 an mp3".to_vec());
        update(&mut app, 1, PlayerEvent::Controllable);
        page_asked(&mut app);
        app.click_status_playback();
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::AudioControl {
                id: 1,
                control: Control::TogglePause,
            }]
        );
        let secs = Duration::from_secs;
        update(
            &mut app,
            1,
            PlayerEvent::State(Reported {
                position: Some(secs(2)),
                paused: true,
                length: Some(secs(9)),
            }),
        );
        assert_eq!(
            app.playback_bar(),
            Some(PlaybackBar {
                voice: false,
                view: AudioView::Playing {
                    position: secs(2),
                    length: Some(secs(9)),
                    paused: true,
                },
                can_pause: true,
                speed: Some(PlaybackSpeed::X1),
            })
        );
    }

    #[test]
    fn deleting_the_message_stops_its_sound() {
        let dir = Dir::new("deleted");
        let (mut app, _commands) = app_with(vec![voice("v1", true), text("t", "hi")], &dir);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 1, &dir);
        app.on_tick();
        assert!(request.control.try_recv().is_err());
        // Deleted, here or elsewhere: its file is gone with it.
        let delete = |app: &mut App| {
            let message = &mut app.rooms[0].messages[0];
            message.kind = MsgKind::Redacted;
            message.file = None;
        };
        delete(&mut app);
        app.on_tick();
        assert_eq!(request.control.try_recv(), Ok(Control::Stop));
        assert!(!app.audio_caps().active);

        // In the browser the page is told.
        let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        select(&mut app, 0);
        app.perform(Action::PlayAudio);
        bytes_arrive(&mut app, 1, opus());
        page_asked(&mut app);
        app.on_tick();
        assert!(page_asked(&mut app).is_empty());
        delete(&mut app);
        app.on_tick();
        assert_eq!(page_asked(&mut app), [stop(1)]);
    }

    #[test]
    fn what_is_asked_of_the_page_prints_no_bytes() {
        let shown = format!(
            "{:?}",
            OsRequest::PlayAudio {
                id: 4,
                bytes: b"secret sound".to_vec(),
                mime: "audio/ogg",
                voice: true,
                speed: PlaybackSpeed::X1_5,
            }
        );
        assert_eq!(
            shown,
            "PlayAudio { id: 4, bytes_len: 12, mime: \"audio/ogg\", voice: true, speed: X1_5 }"
        );
        assert_eq!(format!("{:?}", unlock(true)), "UnlockAudio { voice: true }");
        assert_eq!(format!("{:?}", OsRequest::ReleaseAudio), "ReleaseAudio");
        assert_eq!(
            format!("{:?}", stop(4)),
            "AudioControl { id: 4, control: Stop }"
        );
        assert_eq!(
            format!("{:?}", Fetched::Bytes(b"secret".to_vec())),
            "Fetched::Bytes(6 bytes)"
        );
    }

    #[test]
    fn debug_output_names_no_room_message_file_or_folder() {
        let dir = Dir::new("debug");
        let mut app = playing_app(&dir);
        app.audio.setting = "/home/alice/bin/secret-player".to_owned();
        let shown = format!("{app:?}");
        assert!(shown.contains("AudioState"), "{shown}");
        for private in [
            "!alpha",
            "waves",
            "mxc://",
            "secret-player",
            "matrix-rat-playback",
        ] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
    }

    #[test]
    fn playback_speed_cycles_persists_and_drives_mpv_live() {
        use crate::config::Config;
        use crate::storage::{Key, MemStorage, Storage};
        use crate::ui::hit::HitId;

        let dir = Dir::new("speed-mpv");
        let storage = MemStorage::default();
        let (handle, _commands) = crate::matrix::MatrixHandle::for_test();
        let mut app = App::new_in_scheme(
            &Config::default(),
            Box::new(storage.clone()),
            Box::new(crate::probes::NothingHere),
            Some(handle),
            crate::theme::ColorScheme::Dark,
        );
        app.set_config_stored(true);
        app.set_audio_dir(dir.0.clone());
        app.set_test_player(crate::audio::Kind::Mpv, PathBuf::from("/bin/true"));
        let mut alpha = Room::new("!r:example.org", "Alpha", RoomKind::Room);
        alpha.messages = vec![voice("v1", true)];
        app.rooms = vec![alpha];
        app.active = 0;

        // X cycles 1x -> 1.25x -> 1.5x -> 2x -> 1x and persists `audio_speed`.
        select(&mut app, 0);
        assert_eq!(app.audio.speed, PlaybackSpeed::X1);
        app.perform(Action::PlayAudio);
        let mut request = fetched(&mut app, 1, &dir);
        assert_eq!(request.speed, PlaybackSpeed::X1);

        // Before mpv reports Controllable (e.g. socket never reached), pressing X still
        // queues Control::SetSpeed, keeps started_speed on the bar, and toasts
        // "from the next play".
        app.on_event(key(KeyCode::Char('X')));
        assert_eq!(app.audio.speed, PlaybackSpeed::X1_25);
        assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1));
        assert!(
            toast(&app).contains("from the next play"),
            "expected next-play toast when mpv is not yet controllable: {}",
            toast(&app)
        );
        assert_eq!(
            request.control.try_recv().ok(),
            Some(Control::SetSpeed(PlaybackSpeed::X1_25))
        );
        let saved = Config::load_from(&storage).unwrap();
        assert_eq!(saved.audio_speed, PlaybackSpeed::X1_25);
        assert_eq!(
            app.setting_value(crate::modal::Setting::PlaybackSpeed),
            "1.25×"
        );

        // Once mpv connects its socket (Controllable), bar reflects live speed.
        // When no AudioSpeed pill was drawn on the last frame (e.g. scrolled off-screen
        // or voice draft preview), X still gives toast feedback.
        update(&mut app, 1, PlayerEvent::Controllable);
        assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_25));
        app.toast = None;
        app.hits.clear();
        app.on_event(key(KeyCode::Char('X'))); // 1.5x with no pill in HitMap -> toast shown
        assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
        assert_eq!(toast(&app), "Playback speed: 1.5×");
        assert_eq!(
            request.control.try_recv().ok(),
            Some(Control::SetSpeed(PlaybackSpeed::X1_5))
        );

        // Render timeline so the clickable speed pill is in HitMap, then click it:
        // advances to 2x live with no redundant toast and without stopping playback.
        app.toast = None;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let speed_rect = app
            .hits
            .rect_of(HitId::AudioSpeed)
            .expect("speed pill hit rect on playing audio row");
        app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: speed_rect.x,
            row: speed_rect.y,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.audio.speed, PlaybackSpeed::X2);
        assert!(
            app.toast.is_none(),
            "no toast needed when visible speed pill updated in place"
        );
        assert!(
            app.audio.current.is_some(),
            "clicking speed pill must not stop audio"
        );
        assert_eq!(
            request.control.try_recv().ok(),
            Some(Control::SetSpeed(PlaybackSpeed::X2))
        );

        // Next play starts with the persisted speed (2x).
        app.stop_audio();
        app.perform(Action::PlayAudio);
        let req2 = fetched(&mut app, 2, &dir);
        assert_eq!(req2.speed, PlaybackSpeed::X2);

        // Cycle back to 1x via Settings step.
        app.change_setting(crate::modal::Setting::PlaybackSpeed, 1);
        assert_eq!(app.audio.speed, PlaybackSpeed::X1);
        let raw = String::from_utf8(storage.read(&Key::Config).unwrap().unwrap()).unwrap();
        assert!(raw.contains("audio_speed = \"1x\""), "{raw}");
    }

    #[test]
    fn ffplay_applies_speed_from_next_play_and_paplay_is_greyed_with_reason() {
        use crate::modal::Setting;
        use crate::palette::{Palette, Target};
        use crate::ui::hit::HitId;

        let dir = Dir::new("speed-ff-pa");
        let (mut app, _commands) = app_with(vec![voice("v1", true)], &dir);
        app.set_test_player(crate::audio::Kind::Ffplay, PathBuf::from("/bin/true"));
        select(&mut app, 0);

        // Stepping during Phase::Loading (before bytes arrive) applies to THIS play, so
        // the toast does NOT say "from the next play".
        app.perform(Action::PlayAudio);
        app.perform(Action::PlaybackSpeed); // 1.25x while loading
        assert_eq!(app.audio.speed, PlaybackSpeed::X1_25);
        assert_eq!(toast(&app), "Playback speed: 1.25×");
        let mut req1 = fetched(&mut app, 1, &dir);
        assert_eq!(req1.speed, PlaybackSpeed::X1_25);
        assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_25));

        // Changing speed while ffplay is playing saves 1.5x for the next play, sends no
        // IPC, keeps the bar showing the playing speed (1.25x), and explains why.
        app.perform(Action::PlaybackSpeed);
        assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
        assert_eq!(
            app.audio_bar_speed(),
            Some(PlaybackSpeed::X1_25),
            "bar must keep showing started_speed while ffplay plays"
        );
        assert!(req1.control.try_recv().is_err());
        assert!(
            toast(&app).contains("next play with ffplay"),
            "got toast: {}",
            toast(&app)
        );
        app.stop_audio();
        app.perform(Action::PlayAudio);
        let req2 = fetched(&mut app, 2, &dir);
        assert_eq!(req2.speed, PlaybackSpeed::X1_5);
        assert_eq!(app.audio_bar_speed(), Some(PlaybackSpeed::X1_5));

        // Switch to paplay: speed action + setting are greyed with the reason and bar omits pill.
        app.stop_audio();
        app.set_test_player(crate::audio::Kind::Paplay, PathBuf::from("/bin/true"));
        assert_eq!(app.audio_speed_refused(), Some("needs mpv or ffplay"));
        assert_eq!(app.audio_bar_speed(), None);
        let palette = Palette::open(app.palette_context());
        let act_entry = palette
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::PlaybackSpeed))
            .expect("PlaybackSpeed action in palette");
        assert!(!act_entry.enabled);
        assert!(
            act_entry.title.contains("needs mpv or ffplay"),
            "{}",
            act_entry.title
        );
        let set_entry = palette
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::Setting(Setting::PlaybackSpeed)))
            .expect("PlaybackSpeed setting in palette");
        assert!(!set_entry.enabled);
        assert!(
            set_entry
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("needs mpv or ffplay")),
            "{:?}",
            set_entry.hint
        );

        // Pressing X with paplay leaves speed unchanged and explains why.
        app.perform(Action::PlaybackSpeed);
        assert_eq!(app.audio.speed, PlaybackSpeed::X1_5);
        assert!(
            toast(&app).contains("needs mpv or ffplay"),
            "{}",
            toast(&app)
        );

        // While playing with paplay, the inline bar has no clickable AudioSpeed pill.
        app.perform(Action::PlayAudio);
        let _req3 = fetched(&mut app, 3, &dir);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        assert!(app.hits.rect_of(HitId::AudioSpeed).is_none());
    }

    #[test]
    fn browser_audio_bar_and_play_requests_follow_playback_speed() {
        use crate::ui::hit::HitId;

        let (mut app, _commands) = browser_with(vec![voice("v1", true)], Formats::ALL);
        select(&mut app, 0);
        // Set 1.5x before playing: PlayAudio carries X1_5 (clear pre-play toast so the
        // browser bottom bar shows the live audio controls + speed pill).
        app.perform(Action::PlaybackSpeed); // 1.25x
        app.perform(Action::PlaybackSpeed); // 1.5x
        app.toast = None;
        app.perform(Action::PlayAudio);
        page_asked(&mut app);
        bytes_arrive(&mut app, 1, opus());
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::PlayAudio {
                id: 1,
                bytes: opus(),
                mime: "audio/ogg",
                voice: true,
                speed: PlaybackSpeed::X1_5,
            }]
        );
        update(&mut app, 1, PlayerEvent::Controllable);

        // Clicking the speed pill on the browser bottom bar sends live Control::SetSpeed(X2).
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let bottom_row = 23u16;
        let bar_col = (0..120u16)
            .find(|&x| app.hits.at(x, bottom_row) == Some(HitId::AudioSpeed))
            .expect("bottom bar carries AudioSpeed pill on row 23");
        app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: bar_col,
            row: bottom_row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.audio.speed, PlaybackSpeed::X2);
        assert_eq!(
            page_asked(&mut app),
            [OsRequest::AudioControl {
                id: 1,
                control: Control::SetSpeed(PlaybackSpeed::X2),
            }]
        );
        assert_eq!(app.playback_bar().unwrap().speed, Some(PlaybackSpeed::X2));
        // Live speed step must not overwrite the browser bottom bar with a toast, so a
        // second consecutive click on the speed pill advances cleanly to 1x.
        assert!(app.toast.is_none());
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let bar_col2 = (0..120u16)
            .find(|&x| app.hits.at(x, bottom_row) == Some(HitId::AudioSpeed))
            .expect("AudioSpeed pill remains clickable after live speed step");
        app.on_event(crate::input::InputEvent::Mouse(crate::input::MouseEvent {
            kind: crate::input::MouseEventKind::Down(crate::input::MouseButton::Left),
            column: bar_col2,
            row: bottom_row,
            modifiers: KeyModifiers::NONE,
        }));
        assert_eq!(app.audio.speed, PlaybackSpeed::X1);
    }
}
