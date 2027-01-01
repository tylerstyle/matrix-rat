//! What the app tells the palette when it opens: which room and message it is about, what can be
//! done with them right now, and the rooms, spaces and themes. `App::palette_context` fills it.

use crate::action::Pane;
use crate::app::ComposeMode;
use crate::keymap;
use crate::modal::Setting;
use crate::model::SpaceUnread;
use crate::platform::Platform;

/// Room metadata needed to populate the room-switching entries.
#[derive(Clone)]
pub struct RoomItem {
    pub id: String,
    pub name: String,
    pub unread: u32,
    pub active: bool,
}

/// Hand-written: which room and its name stay out of logs.
impl std::fmt::Debug for RoomItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoomItem")
            .field("unread", &self.unread)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

/// Space metadata needed to populate the space-switching entries.
#[derive(Clone)]
pub struct SpaceItem {
    pub index: usize,
    pub id: String,
    pub name: String,
    pub unread: SpaceUnread,
    pub active: bool,
}

/// Hand-written: which space and its name stay out of logs.
impl std::fmt::Debug for SpaceItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpaceItem")
            .field("index", &self.index)
            .field("unread", &self.unread)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}

/// Availability of timeline actions for the currently selected message.
#[derive(Debug, Clone, Copy, Default)]
pub struct MessageCaps {
    pub has_selection: bool,
    /// The message is the user's own.
    pub own: bool,
    pub pinned: bool,
    pub can_edit: bool,
    pub can_redact: bool,
    pub can_pin: bool,
    pub can_forward: bool,
    pub can_user_info: bool,
    /// The message can be saved for later, and whether it is.
    pub can_keep: bool,
    pub kept: bool,
    pub can_copy: bool,
    pub can_copy_code: bool,
    pub can_save: bool,
    pub can_open: bool,
    pub can_open_thread: bool,
    pub can_jump_to_reply: bool,
    pub failed_retry: bool,
    /// A send of ours whose file was lost (`Message::send_lost`): neither tried again
    /// nor replied to; Discard takes it away.
    pub send_lost: bool,
    /// The message could not be decrypted, and its key can be looked for again.
    pub undecryptable: bool,
}

/// What `x`, `Space` and `X` would do: voice and audio played in the app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioCaps {
    /// Something plays (or loads): `x` stops it, unless another such message is selected.
    pub active: bool,
    /// The selected message can be played here.
    pub can_play: bool,
    /// The selected message is what plays.
    pub selected: bool,
    /// What plays can be paused (mpv), and whether it is.
    pub can_pause: bool,
    pub paused: bool,
    /// Current playback speed setting (`1×`, `1.25×`, `1.5×`, `2×`).
    pub speed: crate::audio::PlaybackSpeed,
    /// Why no sound can be played here, whatever is selected (SSH, no player); `None` where one
    /// can. An account is needed besides.
    pub play_refused: Option<&'static str>,
    /// Why playback speed cannot be changed here (e.g. `paplay`, SSH, no player); `None`
    /// when supported (`mpv`, `ffplay`, or browser).
    pub speed_refused: Option<&'static str>,
}

impl AudioCaps {
    /// Nothing to play, nothing playing.
    #[cfg(test)]
    pub const NONE: Self = Self {
        active: false,
        can_play: false,
        selected: false,
        can_pause: false,
        paused: false,
        speed: crate::audio::PlaybackSpeed::X1,
        play_refused: None,
        speed_refused: None,
    };
}

/// What transcribing or translating would do with the selected message now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NoteOffer {
    /// Not set up on this system; why, in our own words.
    Unavailable(&'static str),
    /// Set up, but no message for it is selected.
    #[default]
    NotThis,
    /// Run the program.
    Run,
    /// It runs: stop it.
    Stop,
    /// Its text is shown: hide it.
    Hide,
    /// Its text is hidden: show it.
    Show,
}

impl NoteOffer {
    /// Whether the action would do something.
    pub fn possible(self) -> bool {
        !matches!(self, NoteOffer::Unavailable(_) | NoteOffer::NotThis)
    }

    /// What the menu and the palette call the action now.
    pub fn title(self, kind: crate::notes::NoteKind) -> &'static str {
        use crate::notes::NoteKind::{Transcript, Translation};
        match (self, kind) {
            (NoteOffer::Stop, Transcript) => "Stop transcribing",
            (NoteOffer::Stop, Translation) => "Stop translating",
            (NoteOffer::Hide, Transcript) => "Hide transcript",
            (NoteOffer::Hide, Translation) => "Hide translation",
            (NoteOffer::Show, Transcript) => "Show transcript",
            (NoteOffer::Show, Translation) => "Show translation",
            (_, Transcript) => "Transcribe voice or audio message",
            (_, Translation) => "Translate message",
        }
    }

    /// The word on the message's button and in the status line.
    pub fn word(self, kind: crate::notes::NoteKind) -> &'static str {
        use crate::notes::NoteKind::{Transcript, Translation};
        match (self, kind) {
            (NoteOffer::Stop, _) => "stop",
            (NoteOffer::Hide, Transcript) => "hide transcript",
            (NoteOffer::Hide, Translation) => "hide translation",
            (NoteOffer::Show, Transcript) => "show transcript",
            (NoteOffer::Show, Translation) => "show translation",
            (_, Transcript) => "transcribe",
            (_, Translation) => "translate",
        }
    }
}

/// What `W` and `L` would do: transcripts and translations under messages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NoteCaps {
    pub transcribe: NoteOffer,
    pub translate: NoteOffer,
    /// The same for making it anew: `Run` where a finished one is there, else why not.
    pub transcribe_again: NoteOffer,
    pub translate_again: NoteOffer,
}

/// What can be done with spaces right now.
#[derive(Clone, Default)]
pub struct SpaceFacts {
    /// The space the room list is narrowed to: its name, and whether we may put
    /// rooms into it.
    pub selected: Option<(String, bool)>,
    /// The target room could be put into some space of ours.
    pub can_add_room: bool,
    /// The target room is directly in the selected space.
    pub in_selected: bool,
}

/// Hand-written: the space's name stays out of logs.
impl std::fmt::Debug for SpaceFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpaceFacts")
            .field(
                "selected",
                &self.selected.as_ref().map(|(_, can_edit)| can_edit),
            )
            .field("can_add_room", &self.can_add_room)
            .field("in_selected", &self.in_selected)
            .finish()
    }
}

/// Snapshot of application state used to construct palette entries and availability.
#[derive(Clone)]
pub struct PaletteContext {
    pub platform: Platform,
    pub focus: Pane,
    pub compose_mode: ComposeMode,
    pub in_invite: bool,
    pub in_knock: bool,
    pub thread_open: bool,
    pub has_room: bool,
    /// The user closed the chat: what is about the open chat is not on offer.
    pub chat_closed: bool,
    /// The picture viewer, or the video that plays over the chat, is open on something
    /// that can be saved: saving and opening in another program act on it, with no
    /// message selected and no chat open too.
    pub viewer_saves: bool,
    pub has_messages: bool,
    /// Whether "edit your last message" has something to edit right now.
    pub can_edit_last: bool,
    /// Whether the open room shows as unread; `None` if there is no room to mark
    /// (none open, or an invitation).
    pub open_unread: Option<bool>,
    pub connected: bool,
    pub own_display_name: Option<String>,
    /// What the settings say beside their rows (`App::setting_value`).
    pub setting_values: Vec<(Setting, String)>,
    /// Voice messages can be recorded in the browser: it can, and the setting is on.
    pub browser_voice: bool,
    /// Why recording a voice message is not offered here, in a few words; `None`
    /// where it is.
    pub record_refused: Option<&'static str>,
    /// The browser's "Notifications when closed": the value, or why it cannot be
    /// switched here, in a few words.
    pub push_when_closed: &'static str,
    /// Whether that row can be switched now.
    pub push_switchable: bool,
    /// Why catching up is not on offer (no summary command, or one that is not
    /// found), in a few words; `None` when it is.
    pub no_summary: Option<&'static str>,
    /// It is known that the user may not invite anybody to `target`.
    pub may_not_invite: bool,
    /// A voice message recording is running (or saving) right now.
    pub recording: bool,
    /// A recorded voice message waits in the composer and can be played here.
    pub can_play_voice_note: bool,
    /// A waiting voice message in the open composer is playing right now.
    pub playing_voice_note: bool,
    pub audio: AudioCaps,
    pub notes: NoteCaps,
    /// How the sync stands, in a word or two.
    pub connection: &'static str,
    /// Why recovery cannot be set up from here, or a new recovery key made, in a few
    /// words; `None` where it can.
    pub recovery_set_up_refused: Option<&'static str>,
    pub recovery_reset_refused: Option<&'static str>,
    /// Why catching messages while logged out cannot be turned on from here, if it cannot.
    pub catch_refused: Option<&'static str>,
    /// Why no device can be added with a QR code from here, in a few words; `None` where
    /// it can, or where the server has yet to be asked.
    pub add_device_refused: Option<&'static str>,
    pub wanted_theme: String,
    pub theme_dark: Option<String>,
    pub theme_light: Option<String>,
    pub themes: Vec<String>,
    pub filter_unread: bool,
    pub filter_people: bool,
    pub all_spaces_unread: SpaceUnread,
    pub all_spaces_active: bool,
    pub spaces: Vec<SpaceItem>,
    pub space_facts: SpaceFacts,
    pub rooms: Vec<RoomItem>,
    pub selection: MessageCaps,
    /// The room that room-level commands (room info, invite, favourite, leave) would
    /// act on, by the rule they follow themselves: its name and kind, so invitations and
    /// pending knocks are labelled cleanly. Not always the open room; `None` if there is
    /// none.
    pub target: Option<(String, crate::model::RoomKind)>,
    /// Whether a browser service-worker update is waiting (`UpdateBanner::Offer`).
    pub update_offer: bool,
    /// Whether a validated local crash note from a previous run is available to view.
    pub has_crash_note: bool,
    /// Something that has to be read waits
    /// ([`Action::ReadNotice`](crate::action::Action::ReadNotice)).
    pub notice_waits: bool,
    /// Whether the Matrix worker stopped unexpectedly and can be restarted manually.
    pub worker_can_restart: bool,
    /// Whether opening a call link is currently possible (active room call or ringing call).
    pub can_open_call: bool,
    /// Whether an incoming call is currently ringing.
    pub ringing_call: bool,
    /// The open room's banner about people whose identity changed, if it has one.
    pub identity: Option<crate::identity::Offer>,
    /// The user's own identity is another one than this device had verified: nobody's
    /// verification is withdrawn before that is settled.
    pub own_replaced: bool,
    /// Whether there is a previously visited room to switch back to.
    pub has_last_room: bool,
    /// Whether the open room was replaced by a room it names (it has a tombstone).
    pub has_successor: bool,
    /// Whether the open room continues an older room (it was made by an upgrade).
    pub has_predecessor: bool,
    /// Whether something in the open room was not sent, and holds up what was written after it.
    pub has_not_sent: bool,
    /// Effective keymap for displaying dynamic shortcuts.
    pub keymap: keymap::Keymap,
}

impl PaletteContext {
    /// What the settings say beside the row of `setting`, if anything.
    pub(super) fn setting_value(&self, setting: Setting) -> Option<String> {
        self.setting_values
            .iter()
            .find(|(of, value)| *of == setting && !value.is_empty())
            .map(|(_, value)| value.clone())
    }
}

/// Hand-written: it holds the user's name, the names of rooms, spaces and themes, and
/// what the settings say (the user's id, the download folder, commands). Counts and what
/// is possible are shown.
impl std::fmt::Debug for PaletteContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteContext")
            .field("platform", &self.platform)
            .field("focus", &self.focus)
            .field("compose_mode", &self.compose_mode)
            .field("in_invite", &self.in_invite)
            .field("in_knock", &self.in_knock)
            .field("thread_open", &self.thread_open)
            .field("has_room", &self.has_room)
            .field("chat_closed", &self.chat_closed)
            .field("viewer_saves", &self.viewer_saves)
            .field("has_messages", &self.has_messages)
            .field("can_edit_last", &self.can_edit_last)
            .field("open_unread", &self.open_unread)
            .field("connected", &self.connected)
            .field("browser_voice", &self.browser_voice)
            .field("recording", &self.recording)
            .field("push_switchable", &self.push_switchable)
            .field("can_play_voice_note", &self.can_play_voice_note)
            .field("playing_voice_note", &self.playing_voice_note)
            .field("audio", &self.audio)
            .field("no_summary", &self.no_summary)
            .field("may_not_invite", &self.may_not_invite)
            .field("connection", &self.connection)
            .field("recovery_set_up_refused", &self.recovery_set_up_refused)
            .field("recovery_reset_refused", &self.recovery_reset_refused)
            .field("catch_refused", &self.catch_refused)
            .field("add_device_refused", &self.add_device_refused)
            .field("themes", &self.themes.len())
            .field("filter_unread", &self.filter_unread)
            .field("filter_people", &self.filter_people)
            .field("has_crash_note", &self.has_crash_note)
            .field("notice_waits", &self.notice_waits)
            .field("worker_can_restart", &self.worker_can_restart)
            .field("all_spaces_unread", &self.all_spaces_unread)
            .field("all_spaces_active", &self.all_spaces_active)
            .field("spaces", &self.spaces)
            .field("space_facts", &self.space_facts)
            .field("rooms", &self.rooms)
            .field("selection", &self.selection)
            .field("target", &self.target.as_ref().map(|(_, kind)| kind))
            .field("update_offer", &self.update_offer)
            .field("can_open_call", &self.can_open_call)
            .field("ringing_call", &self.ringing_call)
            .field("identity", &self.identity)
            .field("has_last_room", &self.has_last_room)
            .field("has_successor", &self.has_successor)
            .field("has_predecessor", &self.has_predecessor)
            .field("has_not_sent", &self.has_not_sent)
            .finish_non_exhaustive()
    }
}
