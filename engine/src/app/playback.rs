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
mod tests;
