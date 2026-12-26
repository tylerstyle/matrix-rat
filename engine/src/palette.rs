//! Command palette state, entry collection, and fuzzy ranking.

use std::borrow::Cow;

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::action::{Action, Pane};
use crate::app::ComposeMode;
use crate::identity::{Offer, Warning};
use crate::keymap;
use crate::lineedit::LineEdit;
use crate::modal::Setting;
use crate::model::SpaceUnread;
use crate::platform::Platform;

/// Broad grouping shown alongside each command palette entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Action,
    Room,
    Space,
    Settings,
    Theme,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::Action => "Action",
            Self::Room => "Room",
            Self::Space => "Space",
            Self::Settings => "Setting",
            Self::Theme => "Theme",
        }
    }
}

/// What running a command palette entry does.
// Tests compare it with `assert_eq!`: there it shows everything, for a failure to be read.
#[cfg_attr(test, derive(Debug))]
#[derive(Clone, PartialEq, Eq)]
pub enum Target {
    Action(Action),
    /// Matrix room id, resolved back to `App::rooms` when executed so background sync
    /// updates cannot redirect to a shifted index.
    Room(String),
    /// Switch to "All rooms" (`None`) or the space at `(index, id)`.
    Space(Option<(usize, String)>),
    Theme(String),
}

/// Outside tests: which room, space or theme stays out of logs.
#[cfg(not(test))]
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Action(action) => f.debug_tuple("Action").field(action).finish(),
            Self::Room(_) => f.write_str("Room"),
            Self::Space(space) => f
                .debug_tuple("Space")
                .field(&space.as_ref().map(|(index, _)| index))
                .finish(),
            Self::Theme(_) => f.write_str("Theme"),
        }
    }
}

/// One row in the command palette.
#[derive(Clone)]
pub struct Entry {
    pub target: Target,
    pub category: Category,
    pub title: String,
    pub hint: Option<String>,
    pub enabled: bool,
    subject: String,
    title_lower: String,
    hint_lower: String,
    aliases: Vec<String>,
    empty_group: u8,
    base_order: usize,
}

/// Hand-written: titles and hints can be the names of rooms, spaces and themes. Of
/// the target only the action or the kind is shown, as `Target` shows everything in
/// tests.
impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let target: &dyn std::fmt::Debug = match &self.target {
            Target::Action(action) => action,
            Target::Room(_) => &"Room",
            Target::Space(_) => &"Space",
            Target::Theme(_) => &"Theme",
        };
        f.debug_struct("Entry")
            .field("target", target)
            .field("category", &self.category)
            .field("enabled", &self.enabled)
            .field("base_order", &self.base_order)
            .finish_non_exhaustive()
    }
}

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
    /// A finished transcript or translation is there and could be made anew.
    pub transcribe_again: bool,
    pub translate_again: bool,
}

/// Source message details when the palette is acting as a "Forward to room" picker.
#[derive(Clone, PartialEq, Eq)]
pub struct ForwardTarget {
    pub from_room_id: String,
    pub event_id: String,
    pub preview: String,
}

/// Hand-written: which room, which message and what it says stay out of logs.
impl std::fmt::Debug for ForwardTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ForwardTarget({} chars)", self.preview.len())
    }
}

/// The room info a picker goes back to: a room's, or a space's.
#[derive(Clone, PartialEq, Eq)]
pub struct InfoBack {
    pub room_id: String,
    pub space: bool,
}

/// What the palette picks a room for when it is used as a room picker.
#[derive(Clone, PartialEq, Eq)]
pub enum Pick {
    /// Forward a message there.
    Forward(ForwardTarget),
    /// Put the picked room (or space) into this space.
    IntoSpace {
        space_id: String,
        space_name: String,
        /// The room info to go back to afterwards.
        back: Option<InfoBack>,
    },
    /// Put this room into the picked space.
    ToSpace {
        room_id: String,
        room_name: String,
        back: Option<InfoBack>,
    },
}

/// Hand-written: which rooms, and what they are called, stay out of logs.
impl std::fmt::Debug for Pick {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Forward(target) => write!(f, "Pick::Forward({target:?})"),
            Self::IntoSpace { back, .. } => write!(f, "Pick::IntoSpace(back: {})", back.is_some()),
            Self::ToSpace { back, .. } => write!(f, "Pick::ToSpace(back: {})", back.is_some()),
        }
    }
}

impl Pick {
    /// Title, footer and the placeholder of the search line.
    pub fn texts(&self) -> (&'static str, &'static str, &'static str) {
        let footer = |back: &Option<InfoBack>| {
            if back.is_some() {
                "↑↓ move · Enter add · Esc back"
            } else {
                "↑↓ move · Enter add · Esc cancel"
            }
        };
        match self {
            Self::Forward(_) => (
                "Forward to room",
                "↑↓ move · Enter forward · Esc cancel",
                "type a room name…",
            ),
            Self::IntoSpace { back, .. } => {
                ("Add a room to the space", footer(back), "type a room name…")
            }
            Self::ToSpace { back, .. } => ("Add to a space", footer(back), "type a space name…"),
        }
    }

    /// What the pick is about, for the line under the search: a label and a name,
    /// safe to show.
    pub fn about(&self) -> (&'static str, String) {
        let (label, about) = match self {
            Self::Forward(target) => ("Message: ", &target.preview),
            Self::IntoSpace { space_name, .. } => ("Space: ", space_name),
            Self::ToSpace { room_name, .. } => ("Room: ", room_name),
        };
        (label, crate::text::sanitize_line(about))
    }

    /// What the list says when nothing matches the search.
    pub fn nothing(&self) -> &'static str {
        match self {
            Self::Forward(_) | Self::IntoSpace { .. } => "no matching rooms",
            Self::ToSpace { .. } => "no matching spaces",
        }
    }

    /// The room info to show again when the pick is over.
    pub fn back(&self) -> Option<&InfoBack> {
        match self {
            Self::Forward(_) => None,
            Self::IntoSpace { back, .. } | Self::ToSpace { back, .. } => back.as_ref(),
        }
    }
}

/// One room (or space) a picker offers.
#[derive(Clone)]
pub struct PickItem {
    pub id: String,
    pub name: String,
    pub hint: Option<String>,
    pub category: Category,
}

/// Hand-written: which room and its name stay out of logs.
impl std::fmt::Debug for PickItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PickItem({:?})", self.category)
    }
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
    pub user_id: Option<String>,
    pub own_display_name: Option<String>,
    pub mouse: bool,
    pub esc_closes_chat: bool,
    /// The `rooms_bar` setting: the line above the chat while the room list is hidden.
    pub rooms_bar: bool,
    pub typing_notices: bool,
    pub read_receipts: bool,
    pub do_not_disturb: bool,
    /// The `window_title` setting: the unread count in the terminal's title.
    pub window_title: bool,
    pub read_markers: bool,
    pub remove_picture_metadata: bool,
    pub room_previews: bool,
    pub link_previews: crate::config::LinkPreviews,
    pub date_style: crate::dates::DateStyle,
    pub skin_tone: crate::emoji::SkinTone,
    pub big_emoji: bool,
    pub animated_images: crate::config::AnimatedImages,
    pub phone_enter: crate::config::PhoneEnter,
    pub text_size: u8,
    pub notifications: bool,
    /// What the browser said about showing them (`Platform::Browser` only).
    pub notification_permission: crate::notify::NotificationPermission,
    pub download_dir: String,
    /// What the settings show for the audio player.
    pub audio_player: String,
    /// What the settings show for the voice recorder.
    pub audio_recorder: String,
    /// Browser-only `record_voice` switch (`Platform::Browser` only).
    pub record_voice: bool,
    /// Whether the browser supports `MediaRecorder` + `audio/webm;codecs=opus`.
    pub record_voice_supported: bool,
    /// Why recording a voice message is not offered here, in a few words; `None`
    /// where it is.
    pub record_refused: Option<&'static str>,
    /// The browser's "Notifications when closed": the value, or why it cannot be
    /// switched here, in a few words.
    pub push_when_closed: &'static str,
    /// Whether that row can be switched now.
    pub push_switchable: bool,
    /// What the settings show for the summary command.
    pub summary_command: String,
    /// Why catching up is not on offer (no summary command, or one that is not
    /// found), in a few words; `None` when it is.
    pub no_summary: Option<&'static str>,
    /// A voice message recording is running (or saving) right now.
    pub recording: bool,
    /// A recorded voice message waits in the composer and can be played here.
    pub can_play_voice_note: bool,
    /// A waiting voice message in the open composer is playing right now.
    pub playing_voice_note: bool,
    pub audio: AudioCaps,
    pub notes: NoteCaps,
    /// What the settings show for the commands that transcribe and translate, the
    /// language translated into, and whether notes are kept in a file.
    pub transcribe_command: String,
    pub translate_command: String,
    pub translate_language: String,
    pub keep_notes: bool,
    pub connection: &'static str,
    pub verify_status: &'static str,
    pub backup_status: &'static str,
    /// Why recovery cannot be set up from here, or a new recovery key made, in a few
    /// words; `None` where it can.
    pub recovery_set_up_refused: Option<&'static str>,
    pub recovery_reset_refused: Option<&'static str>,
    /// Why catching messages while logged out cannot be turned on from here, if it cannot.
    pub catch_refused: Option<&'static str>,
    /// Why no device can be added with a QR code from here, in a few words; `None` where
    /// it can, or where the server has yet to be asked.
    pub add_device_refused: Option<&'static str>,
    pub ignored_users: usize,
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
    /// Something that has to be read waits ([`Action::ReadNotice`]).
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
    /// Effective keymap for displaying dynamic shortcuts.
    pub keymap: keymap::Keymap,
}

/// Hand-written: it holds the user's id and name, the names of rooms, spaces and
/// themes, and the download folder. Settings, counts and what is possible are shown.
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
            .field("mouse", &self.mouse)
            .field("esc_closes_chat", &self.esc_closes_chat)
            .field("rooms_bar", &self.rooms_bar)
            .field("typing_notices", &self.typing_notices)
            .field("read_receipts", &self.read_receipts)
            .field("do_not_disturb", &self.do_not_disturb)
            .field("window_title", &self.window_title)
            .field("read_markers", &self.read_markers)
            .field("remove_picture_metadata", &self.remove_picture_metadata)
            .field("room_previews", &self.room_previews)
            .field("link_previews", &self.link_previews)
            .field("date_style", &self.date_style)
            .field(
                "skin_tone_set",
                &(self.skin_tone != crate::emoji::SkinTone::Default),
            )
            .field("big_emoji", &self.big_emoji)
            .field("animated_images", &self.animated_images)
            .field("phone_enter", &self.phone_enter)
            .field("text_size", &self.text_size)
            .field("notifications", &self.notifications)
            .field("notification_permission", &self.notification_permission)
            .field("recording", &self.recording)
            .field("push_switchable", &self.push_switchable)
            .field("can_play_voice_note", &self.can_play_voice_note)
            .field("playing_voice_note", &self.playing_voice_note)
            .field("audio", &self.audio)
            .field("no_summary", &self.no_summary)
            .field("connection", &self.connection)
            .field("verify_status", &self.verify_status)
            .field("backup_status", &self.backup_status)
            .field("recovery_set_up_refused", &self.recovery_set_up_refused)
            .field("recovery_reset_refused", &self.recovery_reset_refused)
            .field("catch_refused", &self.catch_refused)
            .field("add_device_refused", &self.add_device_refused)
            .field("ignored_users", &self.ignored_users)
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
            .finish_non_exhaustive()
    }
}

/// Snapshot of the selected message when the command palette opened, so message-targeting
/// actions always resolve against the message the user saw and refuse if it vanished or
/// changed state while the palette was open.
#[derive(Clone, PartialEq, Eq)]
pub struct PaletteMessageTarget {
    pub room_id: String,
    pub thread: Option<String>,
    pub item: Option<crate::model::ItemRef>,
    pub id: String,
    pub index: usize,
    pub kind: crate::model::MsgKind,
    pub state: crate::model::SendState,
}

/// Hand-written: room, thread, event and local IDs stay out of logs.
impl std::fmt::Debug for PaletteMessageTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaletteMessageTarget")
            .field("in_thread", &self.thread.is_some())
            .field("has_item", &self.item.is_some())
            .field("kind", &self.kind)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// State for the command palette popup (`Ctrl-P`).
#[derive(Clone)]
pub struct Palette {
    pub query: LineEdit,
    pub entries: Vec<Entry>,
    /// Indices into `entries`, ordered best match first.
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub scroll: usize,
    /// List rows drawn on the last frame, used by PageUp/PageDown.
    pub rows: usize,
    /// Keeps keyboard selection in view on the next draw.
    pub reveal: bool,
    /// When `Some`, the palette picks a room for this.
    pub pick: Option<Pick>,
    /// Selected message captured when the palette opened, so message actions resolve
    /// against that exact message and refuse if it vanished or changed meanwhile.
    pub message_target: Option<PaletteMessageTarget>,
    /// Whether `Action::PlayAudio` was offered as "Stop audio" when the palette opened
    /// (decided alongside its label so choosing it only ever stops playback).
    pub audio_is_stop: bool,
    /// The one person the entries about a changed identity named when the palette opened
    /// (their [`crate::identity::ChangedPerson::number`]; 0 is nobody).
    pub changed_person: u64,
}

/// Hand-written: the entries are the names of rooms, spaces and themes; only how
/// many there are is shown (what was typed is kept out by `LineEdit` itself).
impl std::fmt::Debug for Palette {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Palette")
            .field("query", &self.query)
            .field("entries", &self.entries.len())
            .field("filtered", &self.filtered.len())
            .field("selected", &self.selected)
            .field("scroll", &self.scroll)
            .field("rows", &self.rows)
            .field("reveal", &self.reveal)
            .field("pick", &self.pick)
            .field("message_target", &self.message_target)
            .field("audio_is_stop", &self.audio_is_stop)
            .finish()
    }
}

/// Whether the palette's `PlayAudio` entry represents "Stop audio" rather than playing
/// the selected message.
fn audio_is_stop(audio: AudioCaps) -> bool {
    audio.active && (audio.selected || !audio.can_play)
}

impl Palette {
    /// Builds a command palette populated from the current application context.
    pub fn open(ctx: PaletteContext) -> Self {
        let mut entries = Vec::new();
        collect_actions(&ctx, &mut entries);
        collect_room_management(&ctx, &mut entries);
        collect_rooms(&ctx, &mut entries);
        collect_spaces(&ctx, &mut entries);
        collect_settings(&ctx, &mut entries);
        collect_themes(&ctx, &mut entries);
        let browser_voice =
            ctx.platform.is_browser() && ctx.record_voice && ctx.record_voice_supported;
        entries.retain(|entry| match entry.target {
            Target::Action(action) => action.available_with_voice(ctx.platform, browser_voice),
            Target::Room(_) | Target::Space(_) | Target::Theme(_) => true,
        });

        let stop_audio = audio_is_stop(ctx.audio);
        let mut palette = Self {
            query: LineEdit::new(),
            entries,
            filtered: Vec::new(),
            selected: 0,
            scroll: 0,
            rows: 10,
            reveal: false,
            pick: None,
            message_target: None,
            audio_is_stop: stop_audio,
            changed_person: 0,
        };
        palette.refilter();
        palette
    }

    /// Opens the palette as a room picker for forwarding `target`.
    pub fn open_forward(rooms: &[RoomItem], target: ForwardTarget) -> Self {
        let items: Vec<PickItem> = rooms
            .iter()
            .map(|room| PickItem {
                id: room.id.clone(),
                name: room.name.clone(),
                hint: (room.id == target.from_room_id).then(|| "current".to_owned()),
                category: Category::Room,
            })
            .collect();
        Self::open_pick(&items, Pick::Forward(target))
    }

    /// Opens the palette as a picker of `items` for `pick`. Entries with a hint (the
    /// room a message comes from) go last.
    pub fn open_pick(items: &[PickItem], pick: Pick) -> Self {
        let verb = match &pick {
            Pick::Forward(_) => "forward",
            Pick::IntoSpace { .. } | Pick::ToSpace { .. } => "add",
        };
        let mut entries = Vec::new();
        for item in items {
            let alias = format!("{verb} {}", item.name);
            let last = matches!(pick, Pick::Forward(_)) && item.hint.is_some();
            push_entry(
                &mut entries,
                Target::Room(item.id.clone()),
                item.category,
                item.name.clone(),
                item.hint.clone(),
                item.name.clone(),
                &[&alias],
                true,
                u8::from(last),
            );
        }
        let mut palette = Self {
            query: LineEdit::new(),
            entries,
            filtered: Vec::new(),
            selected: 0,
            scroll: 0,
            rows: 10,
            reveal: false,
            pick: Some(pick),
            message_target: None,
            audio_is_stop: false,
            changed_person: 0,
        };
        palette.refilter();
        palette
    }

    #[cfg(test)]
    pub fn set_query(&mut self, query: String) {
        if self.query.as_str() == query {
            return;
        }
        self.query.set(query);
        self.on_query_changed();
    }

    pub fn on_query_changed(&mut self) {
        self.selected = 0;
        self.scroll = 0;
        self.reveal = true;
        self.refilter();
    }

    /// Moves the selection by `delta`, clamping to the filtered results.
    pub fn step(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            return;
        }
        let max = self.filtered.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max as isize) as usize;
        if next != self.selected {
            self.selected = next;
            self.reveal = true;
        }
    }

    /// Scrolls the viewport without changing selection (mouse wheel).
    pub fn scroll_by(&mut self, delta: isize) {
        let max = self.filtered.len().saturating_sub(self.rows.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
        self.reveal = false;
    }

    #[cfg(test)]
    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entry_at(self.selected)
    }

    pub fn entry_at(&self, filtered_index: usize) -> Option<&Entry> {
        let idx = *self.filtered.get(filtered_index)?;
        self.entries.get(idx)
    }

    fn refilter(&mut self) {
        let raw = self.query.trim();
        if raw.is_empty() {
            let mut indices: Vec<usize> = (0..self.entries.len()).collect();
            indices.sort_by_key(|&i| {
                let e = &self.entries[i];
                (e.empty_group, e.base_order)
            });
            self.filtered = indices;
            return;
        }

        let q = raw.to_lowercase();
        let pattern = Pattern::parse(&q, CaseMatching::Ignore, Normalization::Smart);
        let mut matcher = Matcher::new(Config::DEFAULT);
        let mut buf = Vec::new();
        let mut scored: Vec<(usize, u32)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                score_entry(entry, &q, &pattern, &mut matcher, &mut buf).map(|s| (idx, s))
            })
            .collect();

        scored.sort_by(|&(ai, sa), &(bi, sb)| {
            sb.cmp(&sa)
                .then_with(|| {
                    self.entries[ai]
                        .subject
                        .chars()
                        .count()
                        .cmp(&self.entries[bi].subject.chars().count())
                })
                .then_with(|| {
                    self.entries[ai]
                        .base_order
                        .cmp(&self.entries[bi].base_order)
                })
        });

        self.filtered = scored.into_iter().map(|(idx, _)| idx).collect();
    }
}

#[expect(clippy::too_many_arguments)]
fn push_entry(
    entries: &mut Vec<Entry>,
    target: Target,
    category: Category,
    title: impl Into<String>,
    hint: Option<String>,
    subject: impl Into<String>,
    aliases: &[&str],
    enabled: bool,
    empty_group: u8,
) {
    let title = title.into();
    let title_lower = title.to_lowercase();
    let subject = subject.into().to_lowercase();
    let hint_lower = hint.as_deref().unwrap_or("").to_lowercase();
    let aliases = aliases.iter().map(|a| a.to_lowercase()).collect();
    let order = entries.len();
    entries.push(Entry {
        target,
        category,
        title,
        hint,
        enabled,
        subject,
        title_lower,
        hint_lower,
        aliases,
        empty_group: if enabled { empty_group } else { 5 },
        base_order: order,
    });
}

fn collect_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    if ctx.platform.is_browser() && ctx.update_offer {
        push_entry(
            out,
            Target::Action(Action::ApplyUpdate),
            Category::Action,
            "Reload for new build",
            None,
            "Reload for new build",
            &["reload", "update", "new build", "refresh"],
            true,
            0,
        );
    }
    if ctx.worker_can_restart {
        push_entry(
            out,
            Target::Action(Action::RestartWorker),
            Category::Action,
            "Restart connection",
            None,
            "Restart connection",
            &[
                "restart",
                "reconnect",
                "connection",
                "worker",
                "stopped",
                "crash",
            ],
            true,
            0,
        );
    }
    if ctx.notice_waits {
        push_entry(
            out,
            Target::Action(Action::ReadNotice),
            Category::Action,
            "Read the waiting notice",
            None,
            "Read the waiting notice",
            &["message", "invitation", "answer"],
            true,
            0,
        );
    }
    if ctx.has_crash_note {
        push_entry(
            out,
            Target::Action(Action::ShowCrashNote),
            Category::Action,
            "View last crash note",
            None,
            "View last crash note",
            &[
                "crash",
                "crash note",
                "last crash",
                "bug report",
                "diagnostics",
            ],
            true,
            0,
        );
    }
    // Contextual actions that are only meaningful when active and not bound in DEFAULT.
    if ctx.in_invite {
        push_entry(
            out,
            Target::Action(Action::AcceptInvite),
            Category::Action,
            "Accept invite",
            None,
            "Accept invite",
            &["join room"],
            true,
            0,
        );
        push_entry(
            out,
            Target::Action(Action::DeclineInvite),
            Category::Action,
            "Decline invite…",
            None,
            "Decline invite",
            &["reject invite", "leave room"],
            true,
            0,
        );
    }
    // Without a key of its own by default, so it is not among the bindings below;
    // given one, that binding provides it and it must not be listed twice.
    if ctx.in_knock && ctx.keymap.label_for(Action::WithdrawKnock).is_none() {
        push_entry(
            out,
            Target::Action(Action::WithdrawKnock),
            Category::Action,
            "Withdraw join request",
            None,
            "Withdraw join request",
            &["cancel knock", "withdraw request", "leave room"],
            true,
            0,
        );
    }
    let cancel_hint = ctx
        .keymap
        .label_in(keymap::Context::Composer, Action::CancelCompose)
        .or_else(|| ctx.keymap.label_in(keymap::Context::Composer, Action::Back))
        .map(str::to_owned);
    match ctx.compose_mode {
        ComposeMode::Reply(_) => push_entry(
            out,
            Target::Action(Action::CancelCompose),
            Category::Action,
            "Cancel reply",
            cancel_hint.clone(),
            "Cancel reply",
            &[],
            true,
            0,
        ),
        ComposeMode::Edit(_) => push_entry(
            out,
            Target::Action(Action::CancelCompose),
            Category::Action,
            "Cancel edit",
            cancel_hint,
            "Cancel edit",
            &[],
            true,
            0,
        ),
        ComposeMode::Normal => {}
    }
    // Thread closing is bound via Esc/back when a thread is open rather than its own entry in
    // DEFAULT, so expose it here with state-based availability.
    let close_thread_hint = ctx
        .keymap
        .label_for(Action::CloseThread)
        .or_else(|| ctx.keymap.label_in(keymap::Context::Timeline, Action::Back))
        .map(str::to_owned);
    push_entry(
        out,
        Target::Action(Action::CloseThread),
        Category::Action,
        "Close thread",
        close_thread_hint,
        "Close thread",
        &["back to room", "leave thread", "exit thread"],
        ctx.thread_open,
        0,
    );

    let active_bindings = ctx.keymap.bindings();
    let multi_filter = active_bindings
        .iter()
        .filter(|b| b.action == Action::FocusRoomFilter)
        .count()
        > 1;
    let multi_open = active_bindings
        .iter()
        .filter(|b| b.action == Action::Open)
        .count()
        > 1;

    // Listed above already or handled dynamically below, whether a key is bound to them or not.
    let mut seen: Vec<Action> = vec![
        Action::ToggleUnread,
        Action::MarkAllRead,
        Action::CloseChat,
        Action::PinMessage,
        Action::ForwardMessage,
        Action::DeleteWithReason,
        Action::UserInfo,
        Action::MessageDetails,
        Action::SaveForLater,
        Action::RemindMe,
        Action::OpenSaved,
        Action::CreatePoll,
        Action::OpenStickers,
        // Named after the space, with the spaces.
        Action::SpaceInfo,
        Action::Doctor,
        Action::OpenGallery,
        Action::ArchiveRoom,
        Action::CatchUp,
        Action::LeaveRoom,
        Action::InviteUser,
        Action::CancelCompose,
        Action::DeclineCall,
        Action::GoToNewRoom,
        Action::GoToOldRoom,
        // Named after the person, and only while someone's identity changed.
        Action::IdentityChanges,
        Action::AcceptIdentity,
        Action::WithdrawVerification,
    ];
    for binding in active_bindings {
        if include_keymap_action(binding.action) == ActionInclusion::Skip {
            continue;
        }
        // Prefer the clearer binding when two default keys share an action: Ctrl-K over Alt-R
        // for finding/filtering rooms, and `o` over `v` for opening links/pictures/files.
        if binding.action == Action::FocusRoomFilter && binding.label == "Alt-R" && multi_filter {
            continue;
        }
        if binding.action == Action::Open && binding.label == "v" && multi_open {
            continue;
        }
        if seen.contains(&binding.action) {
            continue;
        }
        seen.push(binding.action);

        let (title, aliases) = action_meta(binding.action, binding.description, ctx);

        let enabled = action_enabled(binding.action, ctx);
        let group = if action_contextual(binding.action, ctx) {
            0
        } else {
            1
        };

        push_entry(
            out,
            Target::Action(binding.action),
            Category::Action,
            title.clone(),
            Some(binding.label.to_string()),
            title,
            aliases,
            enabled,
            group,
        );
    }

    // Keep core actions reachable in the palette even if their keys were unbound.
    for binding in keymap::DEFAULT {
        if include_keymap_action(binding.action) == ActionInclusion::Skip
            || seen.contains(&binding.action)
        {
            continue;
        }
        seen.push(binding.action);
        let (title, aliases) = action_meta(binding.action, binding.description, ctx);
        let enabled = action_enabled(binding.action, ctx);
        let group = if action_contextual(binding.action, ctx) {
            0
        } else {
            1
        };
        push_entry(
            out,
            Target::Action(binding.action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            enabled,
            group,
        );
    }

    // Keep jump-to-extremes actions reachable in the palette even without the Vim preset,
    // and unbound navigation actions always reachable.
    for action in [
        Action::JumpToOldest,
        Action::SidebarTop,
        Action::SidebarBottom,
        Action::JumpToDate,
        Action::SendNotice,
    ] {
        if seen.contains(&action) {
            continue;
        }
        seen.push(action);
        let description = keymap::action_spec(action).map_or("", |spec| spec.description);
        let (title, aliases) = action_meta(action, description, ctx);
        let enabled = action_enabled(action, ctx);
        let group = if action_contextual(action, ctx) { 0 } else { 1 };
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            enabled,
            group,
        );
    }

    // Without a key of its own by default, so it is not among the bindings above;
    // given one, it is, and must not be listed twice.
    if ctx
        .keymap
        .label_in(keymap::Context::Composer, Action::EditLast)
        .is_none()
    {
        push_entry(
            out,
            Target::Action(Action::EditLast),
            Category::Action,
            "Edit your last message",
            None,
            "Edit your last message",
            &["edit last", "correct", "fix typo"],
            ctx.can_edit_last,
            0,
        );
    }

    // Marking rooms has no key by default; named for what it would do right now.
    let key_of = |action| ctx.keymap.label_for(action).map(str::to_owned);
    let toggle_title = match ctx.open_unread {
        Some(true) => "Mark this room as read",
        _ => "Mark this room as unread",
    };
    push_entry(
        out,
        Target::Action(Action::ToggleUnread),
        Category::Action,
        toggle_title,
        key_of(Action::ToggleUnread),
        toggle_title,
        &["mark as read", "mark as unread", "mark read", "mark unread"],
        ctx.open_unread.is_some(),
        1,
    );
    push_entry(
        out,
        Target::Action(Action::MarkAllRead),
        Category::Action,
        "Mark all rooms as read",
        key_of(Action::MarkAllRead),
        "Mark all rooms as read",
        &["mark all as read", "mark everything read", "catch up"],
        true,
        1,
    );
    let pin_title = if ctx.selection.pinned {
        "Unpin message"
    } else {
        "Pin message"
    };
    push_entry(
        out,
        Target::Action(Action::PinMessage),
        Category::Action,
        pin_title,
        key_of(Action::PinMessage),
        pin_title,
        &["pin", "unpin", "pinned message"],
        action_enabled(Action::PinMessage, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::ForwardMessage),
        Category::Action,
        "Forward message…",
        key_of(Action::ForwardMessage),
        "Forward message…",
        &["forward", "share message", "send to room"],
        action_enabled(Action::ForwardMessage, ctx),
        0,
    );
    // No key by default: Del deletes one's own message at once, without a reason.
    let with_reason =
        keymap::action_spec(Action::DeleteWithReason).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::DeleteWithReason),
        Category::Action,
        with_reason,
        key_of(Action::DeleteWithReason),
        with_reason,
        &["delete", "redact", "remove message", "reason"],
        action_enabled(Action::DeleteWithReason, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::UserInfo),
        Category::Action,
        "User info",
        key_of(Action::UserInfo),
        "User info",
        &["profile", "sender", "member", "author", "identity"],
        action_enabled(Action::UserInfo, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::MessageDetails),
        Category::Action,
        "Message details",
        key_of(Action::MessageDetails),
        "Message details",
        &[
            "details", "source", "json", "event id", "info", "read by", "when",
        ],
        action_enabled(Action::MessageDetails, ctx),
        0,
    );
    let keep_title = if ctx.selection.kept {
        "Remove message from saved"
    } else {
        "Save message for later"
    };
    push_entry(
        out,
        Target::Action(Action::SaveForLater),
        Category::Action,
        keep_title,
        key_of(Action::SaveForLater),
        keep_title,
        &["save", "unsave", "bookmark", "later", "mark message"],
        action_enabled(Action::SaveForLater, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::RemindMe),
        Category::Action,
        "Remind me of this message…",
        key_of(Action::RemindMe),
        "Remind me of this message…",
        &["reminder", "remind", "later", "snooze", "alarm"],
        action_enabled(Action::RemindMe, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::OpenSaved),
        Category::Action,
        "Saved messages and reminders",
        key_of(Action::OpenSaved),
        "Saved messages and reminders",
        &[
            "saved",
            "bookmarks",
            "reminders",
            "later",
            "marked messages",
        ],
        true,
        0,
    );
    push_entry(
        out,
        Target::Action(Action::CreatePoll),
        Category::Action,
        "Start a poll…",
        key_of(Action::CreatePoll),
        "Start a poll…",
        &["poll", "vote", "question", "survey"],
        action_enabled(Action::CreatePoll, ctx),
        0,
    );
    push_entry(
        out,
        Target::Action(Action::OpenStickers),
        Category::Action,
        "Send a sticker…",
        key_of(Action::OpenStickers),
        "Send a sticker…",
        &["sticker", "image pack", "emote"],
        action_enabled(Action::OpenStickers, ctx),
        0,
    );
    // While the composer has the text focus only (a phone's keyboard is up then, and a
    // long press belongs to the system's text selection): the menu's "Line break" here,
    // where the palette keeps the keyboard and the field's focus.
    if action_enabled(Action::Newline, ctx) {
        let line_break =
            keymap::action_spec(Action::Newline).map_or("Line break", |spec| spec.description);
        let hint = if ctx.platform.is_browser() {
            // The key a phone can latch on its key bar, as the composer's menu shows it.
            ctx.keymap
                .labels_from(keymap::Context::Composer, Action::Newline)
                .into_iter()
                .next_back()
                .map(str::to_owned)
        } else {
            ctx.keymap
                .label_in(keymap::Context::Composer, Action::Newline)
                .map(str::to_owned)
        };
        push_entry(
            out,
            Target::Action(Action::Newline),
            Category::Action,
            line_break,
            hint,
            line_break,
            &["newline", "new line", "insert line break", "return"],
            true,
            0,
        );
    }
    // No key by default: the "Rooms" label of the rooms bar is its usual way.
    let close_chat = keymap::action_spec(Action::CloseChat).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::CloseChat),
        Category::Action,
        close_chat,
        key_of(Action::CloseChat),
        close_chat,
        &["rooms", "room list", "back to the rooms", "no chat open"],
        action_enabled(Action::CloseChat, ctx),
        1,
    );
    // No key by default: it is looked for when something does not work.
    let doctor = keymap::action_spec(Action::Doctor).map_or("", |spec| spec.description);
    let doctor_aliases: &[&str] = if ctx.platform.is_browser() {
        &[
            "doctor",
            "diagnostics",
            "troubleshooting",
            "bug report",
            "browser",
            "does not work",
        ]
    } else {
        &[
            "doctor",
            "diagnostics",
            "troubleshooting",
            "bug report",
            "terminal",
            "does not work",
        ]
    };
    push_entry(
        out,
        Target::Action(Action::Doctor),
        Category::Action,
        doctor,
        key_of(Action::Doctor),
        doctor,
        doctor_aliases,
        true,
        1,
    );
    if ctx.ringing_call || ctx.keymap.label_for(Action::DeclineCall).is_some() {
        push_entry(
            out,
            Target::Action(Action::DeclineCall),
            Category::Action,
            "Decline call",
            key_of(Action::DeclineCall),
            "Decline call",
            &["decline call", "reject call", "hang up", "ringing"],
            action_enabled(Action::DeclineCall, ctx),
            0,
        );
    }
    // A replaced room, and the room that replaced it: where it is one of them, or
    // where the user gave the action a key.
    for (action, there) in [
        (Action::GoToNewRoom, ctx.has_successor),
        (Action::GoToOldRoom, ctx.has_predecessor),
    ] {
        if there || ctx.keymap.label_for(action).is_some() {
            let description = keymap::action_spec(action).map_or("", |spec| spec.description);
            let (title, aliases) = action_meta(action, description, ctx);
            push_entry(
                out,
                Target::Action(action),
                Category::Action,
                &*title,
                key_of(action),
                &*title,
                aliases,
                action_enabled(action, ctx),
                0,
            );
        }
    }
    collect_identity_actions(ctx, out);
    collect_gallery_action(ctx, out);
    collect_room_text_actions(ctx, out);
}

/// The room's gallery of pictures, videos and files: listed whether a key is bound
/// to it or not (none is by default).
/// What to do about people whose identity changed: offered while the open room says
/// so (or a key is bound to it), the one person named.
fn collect_identity_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for action in [
        Action::AcceptIdentity,
        Action::WithdrawVerification,
        Action::IdentityChanges,
    ] {
        let key = ctx.keymap.label_for(action).map(str::to_owned);
        if ctx.identity.is_none() && key.is_none() {
            continue;
        }
        let description = keymap::action_spec(action).map_or("", |spec| spec.description);
        let (title, aliases) = action_meta(action, description, ctx);
        let enabled = action_enabled(action, ctx);
        // With one person, only the way that fits them is offered.
        if !enabled && key.is_none() {
            continue;
        }
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            key,
            title,
            aliases,
            enabled,
            u8::from(!action_contextual(action, ctx)),
        );
    }
}

fn collect_gallery_action(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    let action = Action::OpenGallery;
    let description = keymap::action_spec(action).map_or("", |spec| spec.description);
    let (title, aliases) = action_meta(action, description, ctx);
    push_entry(
        out,
        Target::Action(action),
        Category::Action,
        title.clone(),
        ctx.keymap.label_for(action).map(str::to_owned),
        title,
        aliases,
        action_enabled(action, ctx),
        1,
    );
}

/// The two room-level entries that work on a room's text: an archive, and a summary
/// of what is unread. Without a summary command the second is greyed and says why.
fn collect_room_text_actions(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    let key_of = |action| ctx.keymap.label_for(action).map(str::to_owned);
    let archive = keymap::action_spec(Action::ArchiveRoom).map_or("", |spec| spec.description);
    push_entry(
        out,
        Target::Action(Action::ArchiveRoom),
        Category::Action,
        archive,
        key_of(Action::ArchiveRoom),
        archive,
        &[
            "archive",
            "export",
            "save room",
            "markdown",
            "backup",
            "history",
        ],
        action_enabled(Action::ArchiveRoom, ctx),
        1,
    );
    let catch_up = match ctx.no_summary {
        Some(why) => format!("Catch up on unread messages ({why})"),
        None => "Catch up on unread messages (summary)".to_owned(),
    };
    push_entry(
        out,
        Target::Action(Action::CatchUp),
        Category::Action,
        catch_up.clone(),
        key_of(Action::CatchUp),
        catch_up,
        &[
            "catch up",
            "summary",
            "summarise",
            "summarize",
            "unread",
            "tl;dr",
        ],
        action_enabled(Action::CatchUp, ctx),
        1,
    );
}

#[derive(PartialEq, Eq)]
enum ActionInclusion {
    Include,
    Skip,
}

fn include_keymap_action(action: Action) -> ActionInclusion {
    match action {
        // Movement, line-by-line cursor stepping, raw compose keys, room-list stepping,
        // and the palette itself do not make sense to trigger from inside the command palette.
        Action::OpenPalette
        | Action::FocusNext
        | Action::FocusPrev
        | Action::FocusDir(_)
        | Action::PageUp
        | Action::PageDown
        | Action::Back
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::RoomPrev
        | Action::RoomNext
        | Action::Send
        // "Line break" is pushed in `collect_actions`, only while the composer has the
        // text focus: never listed twice, never offered in the messages or the room list.
        | Action::Newline
        | Action::SeekAudio(_)
        // "Reload for new build" is pushed in `collect_actions` only when offered.
        | Action::ShowCrashNote
        | Action::ReadNotice
        | Action::RestartWorker
        | Action::ApplyUpdate => ActionInclusion::Skip,
        Action::Quit
        | Action::Suspend
        | Action::Focus(_)
        | Action::FocusRoomFilter
        | Action::ToggleHelp
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::CloseChat
        | Action::JumpToNewest
        | Action::Reply
        | Action::Edit
        | Action::React
        | Action::Delete
        | Action::DeleteWithReason
        | Action::Copy
        | Action::CopyCode
        | Action::Open
        | Action::OpenExternal
        | Action::JumpToReply
        | Action::CancelCompose
        | Action::EditLast
        | Action::ComposeInEditor
        | Action::OpenEmoji
        | Action::AcceptInvite
        | Action::DeclineInvite
        | Action::WithdrawKnock
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomActive
        | Action::Search
        | Action::SearchEverywhere
        | Action::SpaceNext
        | Action::SpacePrev
        | Action::SpaceInfo
        | Action::FilterUnread
        | Action::FilterPeople
        | Action::Save
        | Action::Verify(_)
        | Action::OpenThread
        | Action::CloseThread
        | Action::Attach
        | Action::RecordVoice
        | Action::PastePicture
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::RoomInfo
        | Action::LeaveRoom
        | Action::InviteUser
        | Action::Manage(_)
        | Action::ContextMenu
        | Action::JumpToOldest
        | Action::SidebarTop
        | Action::SidebarBottom
        | Action::JumpToUnread
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::PinMessage
        | Action::OpenPinned
        | Action::OpenThreads
        | Action::OpenGallery
        | Action::ForwardMessage
        | Action::Devices(_)
        | Action::RetryDecryption
        | Action::UserInfo
        | Action::MessageDetails
        | Action::CreatePoll
        | Action::OpenStickers
        | Action::PlayAudio
        | Action::PlayVoiceNote
        | Action::PauseAudio
        | Action::PlaybackSpeed
        | Action::Transcribe
        | Action::Translate
        | Action::TranscribeAgain
        | Action::TranslateAgain
        | Action::SaveForLater
        | Action::RemindMe
        | Action::OpenSaved
        | Action::Doctor
        | Action::ArchiveRoom
        | Action::CatchUp
        | Action::OpenCall
        | Action::DeclineCall
        | Action::LastRoom
        | Action::JumpToDate
        | Action::SendNotice
        | Action::GoToNewRoom
        | Action::GoToOldRoom
        | Action::IdentityChanges
        | Action::AcceptIdentity
        | Action::WithdrawVerification => ActionInclusion::Include,
        // The list's own controls, for its rows.
        Action::Identity(_) => ActionInclusion::Skip,
    }
}

fn action_enabled(action: Action, ctx: &PaletteContext) -> bool {
    let sel = ctx.selection;
    let in_pending = ctx.in_invite || ctx.in_knock;
    // With no chat open, nothing about the open chat would be performed; what the
    // picture viewer shows, or the video that plays over the chat, is not about it.
    let viewer = matches!(action, Action::Save | Action::OpenExternal) && ctx.viewer_saves;
    if ctx.chat_closed && action.needs_open_chat() && !viewer {
        return false;
    }
    match action {
        Action::Reply => sel.has_selection && !sel.send_lost,
        Action::Edit => sel.can_edit,
        Action::React => sel.has_selection,
        Action::Delete => sel.has_selection && sel.can_redact,
        // Where Delete is offered, on one's own messages: others' ask for a reason anyway.
        Action::DeleteWithReason => sel.has_selection && sel.can_redact && sel.own,
        Action::PinMessage => sel.can_pin,
        Action::ForwardMessage => sel.can_forward,
        Action::RetryDecryption => sel.undecryptable,
        Action::UserInfo => sel.can_user_info,
        Action::MessageDetails => sel.has_selection,
        Action::SaveForLater | Action::RemindMe => sel.can_keep,
        Action::OpenPinned => ctx.has_room && !in_pending,
        // About the room that room info would show, as in the room's menu.
        Action::OpenThreads | Action::OpenGallery | Action::InviteUser => ctx
            .target
            .as_ref()
            .is_some_and(|(_, kind)| !kind.is_pending()),
        // About the room that room info would show; a summary needs its command too.
        Action::ArchiveRoom | Action::CatchUp => {
            ctx.target
                .as_ref()
                .is_some_and(|(_, kind)| !kind.is_pending())
                && ctx.connected
                && (action == Action::ArchiveRoom || ctx.no_summary.is_none())
        }
        Action::Copy => sel.can_copy,
        Action::CopyCode => sel.can_copy_code,
        Action::Save | Action::OpenExternal => sel.can_save || ctx.viewer_saves,
        Action::PlayAudio => ctx.audio.can_play || ctx.audio.active,
        Action::PauseAudio => ctx.audio.can_pause,
        Action::PlaybackSpeed => ctx.audio.speed_refused.is_none(),
        Action::Transcribe => ctx.notes.transcribe.possible(),
        Action::TranscribeAgain => ctx.notes.transcribe_again,
        Action::TranslateAgain => ctx.notes.translate_again,
        Action::Translate => ctx.notes.translate.possible(),
        Action::Open => sel.can_open,
        Action::OpenThread => sel.can_open_thread,
        Action::JumpToReply => sel.can_jump_to_reply,
        Action::CloseThread => ctx.thread_open,
        Action::EditLast => ctx.can_edit_last,
        Action::Attach | Action::PastePicture | Action::CreatePoll | Action::OpenStickers => {
            ctx.has_room && !in_pending && !matches!(ctx.compose_mode, ComposeMode::Edit(_))
        }
        // As attaching a file, and only where something records — except while one
        // runs, when it stops it whatever became of the recorder since.
        Action::RecordVoice => {
            ctx.recording
                || (ctx.record_refused.is_none()
                    && ctx.has_room
                    && !in_pending
                    && !matches!(ctx.compose_mode, ComposeMode::Edit(_)))
        }
        Action::PlayVoiceNote => ctx.playing_voice_note || ctx.can_play_voice_note,
        Action::ComposeInEditor => ctx.has_room && !in_pending,
        Action::JumpToNewest | Action::JumpToOldest | Action::JumpToUnread => {
            ctx.has_room && ctx.has_messages
        }
        Action::CancelCompose => !matches!(ctx.compose_mode, ComposeMode::Normal),
        // Only where the composer takes the text: it breaks the line there.
        Action::Newline => {
            ctx.focus == Pane::Composer && ctx.has_room && !ctx.chat_closed && !in_pending
        }
        Action::AcceptInvite | Action::DeclineInvite => ctx.in_invite,
        Action::WithdrawKnock => ctx.in_knock,
        Action::RoomInfo | Action::LeaveRoom => ctx.target.is_some(),
        Action::Search => ctx.has_room && !in_pending,
        Action::SpaceNext | Action::SpacePrev => !ctx.spaces.is_empty(),
        Action::ApplyUpdate => ctx.platform.is_browser() && ctx.update_offer,
        Action::ShowCrashNote => ctx.has_crash_note,
        Action::ReadNotice => ctx.notice_waits,
        Action::RestartWorker => ctx.worker_can_restart,
        Action::OpenCall => ctx.can_open_call,
        Action::DeclineCall => ctx.ringing_call,
        Action::IdentityChanges => ctx.identity.is_some(),
        Action::AcceptIdentity => !matches!(
            ctx.identity,
            None | Some(
                Offer::One {
                    warning: Warning::VerifiedChanged | Warning::Lapsed,
                    ..
                } | Offer::Lapsed(_)
            )
        ),
        Action::WithdrawVerification => {
            !ctx.own_replaced
                && !matches!(
                    ctx.identity,
                    None | Some(
                        Offer::One {
                            warning: Warning::Changed | Warning::Lapsed,
                            ..
                        } | Offer::Lapsed(_)
                    )
                )
        }
        Action::Identity(_) => false,
        Action::LastRoom => ctx.has_last_room,
        Action::GoToNewRoom => ctx.has_successor,
        Action::GoToOldRoom => ctx.has_predecessor,
        Action::JumpToDate | Action::SendNotice => {
            ctx.has_room
                && !in_pending
                && !ctx.chat_closed
                && !matches!(ctx.compose_mode, ComposeMode::Edit(_))
        }
        Action::ContextMenu => ctx.focus != Pane::Timeline || sel.has_selection,
        Action::Quit
        | Action::Suspend
        | Action::FocusNext
        | Action::FocusPrev
        | Action::Focus(_)
        | Action::FocusDir(_)
        | Action::FocusRoomFilter
        | Action::ToggleHelp
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::Back
        | Action::CloseChat
        | Action::PageUp
        | Action::PageDown
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::Send
        | Action::OpenEmoji
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomPrev
        | Action::RoomNext
        | Action::RoomActive
        | Action::SearchEverywhere
        | Action::SpaceInfo
        | Action::FilterUnread
        | Action::FilterPeople
        | Action::Verify(_)
        | Action::OpenPalette
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::Manage(_)
        | Action::SidebarTop
        | Action::SidebarBottom
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::Devices(_)
        | Action::SeekAudio(_)
        | Action::OpenSaved
        | Action::Doctor => true,
    }
}

fn action_meta<'a>(
    action: Action,
    description: &'a str,
    ctx: &PaletteContext,
) -> (Cow<'a, str>, &'static [&'static str]) {
    match action {
        Action::Reply if ctx.selection.failed_retry => (
            Cow::Borrowed("Try sending again"),
            &["retry failed message", "reply"],
        ),
        Action::SearchEverywhere => (
            Cow::Borrowed(description),
            &["search messages", "global search", "find across rooms"],
        ),
        Action::FocusRoomFilter => (Cow::Borrowed(description), &["filter rooms", "alt-r"]),
        // The room's settings are a part of that window.
        Action::RoomInfo => (
            Cow::Borrowed(description),
            &[
                "room settings",
                "guest access",
                "who can join",
                "join rule",
                "room directory",
                "public directory",
                "who can read history",
                "permissions",
                "room picture",
                "room addresses",
                "upgrade room",
            ],
        ),
        Action::FilterUnread => (
            if ctx.filter_unread {
                Cow::Owned(format!("{description} (on)"))
            } else {
                Cow::Borrowed(description)
            },
            &[
                "unread rooms only",
                "unread only",
                "quick filter",
                "unread filter",
            ],
        ),
        Action::FilterPeople => (
            if ctx.filter_people {
                Cow::Owned(format!("{description} (on)"))
            } else {
                Cow::Borrowed(description)
            },
            &[
                "direct chats only",
                "people only",
                "dm filter",
                "quick filter",
            ],
        ),
        Action::Open => (Cow::Borrowed(description), &["view picture"]),
        // Stopping where something plays and `x` would stop it.
        Action::PlayAudio => (
            Cow::Borrowed(if audio_is_stop(ctx.audio) {
                "Stop audio"
            } else {
                "Play voice or audio message"
            }),
            &["sound", "voice message", "listen", "stop audio"],
        ),
        Action::PauseAudio => (
            Cow::Borrowed(if ctx.audio.paused {
                "Resume audio"
            } else {
                "Pause audio"
            }),
            &["sound", "voice message"],
        ),
        Action::PlaybackSpeed => (
            match ctx.audio.speed_refused {
                Some(why) => Cow::Owned(format!("{description} ({why})")),
                None => Cow::Owned(format!("{description} ({})", ctx.audio.speed.label())),
            },
            &[
                "playback speed",
                "speed",
                "faster",
                "slower",
                "voice message",
                "1.25x",
                "1.5x",
                "2x",
            ],
        ),
        // Greyed with the reason where it is not set up.
        Action::Transcribe => (
            note_title(ctx.notes.transcribe, crate::notes::NoteKind::Transcript),
            &["speech to text", "voice message", "whisper", "transcript"],
        ),
        Action::Translate => (
            note_title(ctx.notes.translate, crate::notes::NoteKind::Translation),
            &["translation", "language"],
        ),
        Action::OpenThread => (Cow::Borrowed(description), &["thread", "replies"]),
        Action::JumpToReply => (Cow::Borrowed(description), &["parent", "original", "reply"]),
        Action::Attach => (
            Cow::Borrowed(description),
            &["upload", "send file", "attach"],
        ),
        // Stopping while one runs; otherwise greyed with the reason where the machine
        // has nothing to record with.
        Action::RecordVoice => (
            if ctx.recording {
                Cow::Borrowed("Stop recording")
            } else {
                match ctx.record_refused {
                    Some(why) => Cow::Owned(format!("{description} ({why})")),
                    None => Cow::Borrowed(description),
                }
            },
            &[
                "voice note",
                "microphone",
                "audio message",
                "record",
                "stop recording",
            ],
        ),
        Action::PlayVoiceNote => (
            Cow::Borrowed(if ctx.playing_voice_note {
                "Stop waiting voice message"
            } else {
                description
            }),
            &[
                "voice note",
                "listen",
                "play voice",
                "preview",
                "stop voice",
            ],
        ),
        Action::PastePicture => (
            Cow::Borrowed(description),
            &["paste image", "screenshot", "clipboard", "attach picture"],
        ),
        Action::ToggleHelp => (
            Cow::Borrowed(description),
            &["key bindings", "shortcuts", "help"],
        ),
        Action::JumpToUnread => (
            Cow::Borrowed(description),
            &["new messages", "unread line", "first new message"],
        ),
        Action::RoomActive => (
            Cow::Borrowed(description),
            &["next unread room", "active room", "go to notification"],
        ),
        Action::OpenPinned => (
            Cow::Borrowed(description),
            &["pinned messages", "pins", "bookmarks"],
        ),
        Action::OpenThreads => (
            Cow::Borrowed(description),
            &["threads", "thread list", "replies", "conversations"],
        ),
        Action::OpenGallery => (
            Cow::Borrowed(description),
            &[
                "gallery",
                "files",
                "pictures",
                "photos",
                "images",
                "videos",
                "media",
                "attachments",
                "downloads",
            ],
        ),
        Action::WithdrawKnock => (
            Cow::Borrowed(description),
            &["cancel knock", "withdraw request", "leave room"],
        ),
        Action::Delete => (
            Cow::Borrowed(description),
            &["delete", "redact", "remove message"],
        ),
        Action::Quit
        | Action::Suspend
        | Action::FocusNext
        | Action::FocusPrev
        | Action::Focus(_)
        | Action::FocusDir(_)
        | Action::CycleTheme
        | Action::ToggleSidebar
        | Action::Back
        | Action::CloseChat
        | Action::PageUp
        | Action::PageDown
        | Action::JumpToNewest
        | Action::SidebarUp
        | Action::SidebarDown
        | Action::SidebarOpen
        | Action::SelectOlder
        | Action::SelectNewer
        | Action::Reply
        | Action::Edit
        | Action::React
        | Action::DeleteWithReason
        | Action::Copy
        | Action::CopyCode
        | Action::OpenExternal
        | Action::Send
        | Action::Newline
        | Action::CancelCompose
        | Action::EditLast
        | Action::ComposeInEditor
        | Action::OpenEmoji
        | Action::AcceptInvite
        | Action::DeclineInvite
        | Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::OpenSettings
        | Action::StartVerification
        | Action::RoomPrev
        | Action::RoomNext
        | Action::Search
        | Action::SpaceNext
        | Action::SpacePrev
        | Action::SpaceInfo
        | Action::Verify(_)
        | Action::CloseThread
        | Action::OpenPalette
        | Action::OpenRoom(_)
        | Action::SelectTheme(_)
        | Action::Setting(_)
        | Action::NewRoom
        | Action::LeaveRoom
        | Action::InviteUser
        | Action::Manage(_)
        | Action::ToggleUnread
        | Action::MarkAllRead
        | Action::PinMessage
        | Action::ForwardMessage
        | Action::Devices(_)
        | Action::RetryDecryption
        | Action::UserInfo
        | Action::MessageDetails
        | Action::CreatePoll
        | Action::OpenStickers
        | Action::SeekAudio(_)
        | Action::TranscribeAgain
        | Action::TranslateAgain
        | Action::SaveForLater
        | Action::RemindMe
        | Action::OpenSaved
        | Action::Doctor
        | Action::ArchiveRoom
        | Action::CatchUp
        | Action::ShowCrashNote
        | Action::ReadNotice
        | Action::RestartWorker
        | Action::ApplyUpdate => (Cow::Borrowed(description), &[]),
        Action::ContextMenu => (
            if ctx.focus == Pane::Timeline && !ctx.selection.has_selection {
                Cow::Owned(format!("{description} (no message is selected)"))
            } else {
                Cow::Borrowed(description)
            },
            &[],
        ),
        Action::Save => (
            Cow::Borrowed(description),
            &["download original", "download", "save original"],
        ),
        Action::OpenCall => (
            Cow::Borrowed("Open call in browser"),
            &["call", "join call", "voice", "video", "matrix.to"],
        ),
        Action::DeclineCall => (
            Cow::Borrowed("Decline call"),
            &["decline", "reject call", "hang up", "ringing"],
        ),
        Action::JumpToOldest => (
            Cow::Borrowed(description),
            &["oldest", "first message", "top", "start of room", "history"],
        ),
        Action::SidebarTop => (
            Cow::Borrowed(description),
            &["top", "first room", "room list", "sidebar"],
        ),
        Action::SidebarBottom => (
            Cow::Borrowed(description),
            &["bottom", "last room", "room list", "sidebar"],
        ),
        Action::LastRoom => (
            Cow::Borrowed("Last visited room"),
            &[
                "previous room",
                "last room",
                "back",
                "switch back",
                "alternate room",
            ],
        ),
        Action::JumpToDate => (
            Cow::Borrowed(description),
            &["goto", "/goto", "date", "calendar", "history", "timestamp"],
        ),
        Action::SendNotice => (
            Cow::Borrowed(description),
            &["notice", "/notice", "m.notice", "muted", "bot"],
        ),
        Action::GoToNewRoom => (
            Cow::Borrowed("Go to new room"),
            &[
                "replaced",
                "upgraded",
                "tombstone",
                "continues in",
                "successor",
            ],
        ),
        Action::GoToOldRoom => (
            Cow::Borrowed("Go to old room"),
            &[
                "replaced",
                "upgraded",
                "predecessor",
                "previous room",
                "history",
            ],
        ),
        Action::IdentityChanges => (Cow::Borrowed(description), IDENTITY_ALIASES),
        Action::AcceptIdentity => (
            match &ctx.identity {
                Some(Offer::One {
                    name,
                    warning: Warning::Changed,
                }) => Cow::Owned(format!("Accept {}'s new identity", palette_name(name))),
                Some(
                    Offer::One {
                        warning: Warning::VerifiedChanged | Warning::Lapsed,
                        ..
                    }
                    | Offer::Many(_)
                    | Offer::Lapsed(_),
                )
                | None => Cow::Borrowed(description),
            },
            IDENTITY_ALIASES,
        ),
        Action::WithdrawVerification => (
            match &ctx.identity {
                Some(Offer::One {
                    name,
                    warning: Warning::VerifiedChanged,
                }) => Cow::Owned(format!(
                    "Withdraw the verification of {}",
                    palette_name(name)
                )),
                Some(
                    Offer::One {
                        warning: Warning::Changed | Warning::Lapsed,
                        ..
                    }
                    | Offer::Many(_)
                    | Offer::Lapsed(_),
                )
                | None => Cow::Borrowed(description),
            },
            IDENTITY_ALIASES,
        ),
        Action::Identity(_) => (Cow::Borrowed(description), &[]),
    }
}

/// What the entries about changed identities are found by, besides their titles.
const IDENTITY_ALIASES: &[&str] = &[
    "identity",
    "identity changed",
    "keys changed",
    "new keys",
    "trust",
    "security",
    "verification",
];

/// A person's name in an entry's title: short enough to leave the words around it.
fn palette_name(name: &str) -> String {
    crate::text::truncate(name, 32)
}

/// The palette's name for transcribing or translating: what it would do now, or why it
/// is not on offer.
fn note_title(offer: NoteOffer, kind: crate::notes::NoteKind) -> Cow<'static, str> {
    match offer {
        NoteOffer::Unavailable(why) => Cow::Owned(format!("{} ({why})", offer.title(kind))),
        offer @ (NoteOffer::NotThis
        | NoteOffer::Run
        | NoteOffer::Stop
        | NoteOffer::Hide
        | NoteOffer::Show) => Cow::Borrowed(offer.title(kind)),
    }
}

fn action_contextual(action: Action, ctx: &PaletteContext) -> bool {
    if action == Action::WithdrawKnock {
        return ctx.in_knock;
    }
    if action == Action::OpenCall {
        return ctx.can_open_call;
    }
    if action == Action::DeclineCall {
        return ctx.ringing_call;
    }
    if action == Action::GoToNewRoom {
        return ctx.has_successor;
    }
    if action == Action::GoToOldRoom {
        return ctx.has_predecessor;
    }
    if matches!(
        action,
        Action::IdentityChanges | Action::AcceptIdentity | Action::WithdrawVerification
    ) {
        return ctx.identity.is_some();
    }
    match ctx.focus {
        Pane::Timeline => matches!(
            action,
            Action::Reply
                | Action::Edit
                | Action::React
                | Action::Delete
                | Action::DeleteWithReason
                | Action::Copy
                | Action::CopyCode
                | Action::Save
                | Action::Open
                | Action::OpenExternal
                | Action::PlayAudio
                | Action::PauseAudio
                | Action::PlaybackSpeed
                | Action::Transcribe
                | Action::Translate
                | Action::TranscribeAgain
                | Action::TranslateAgain
                | Action::OpenThread
                | Action::JumpToReply
                | Action::PinMessage
                | Action::ForwardMessage
                | Action::RetryDecryption
                | Action::UserInfo
                | Action::MessageDetails
                | Action::SaveForLater
                | Action::RemindMe
                | Action::OpenSaved
                | Action::OpenPinned
                | Action::OpenThreads
                | Action::JumpToNewest
                | Action::JumpToOldest
        ),
        Pane::Sidebar => matches!(
            action,
            Action::FocusRoomFilter | Action::FilterUnread | Action::FilterPeople
        ),
        Pane::Composer => matches!(
            action,
            Action::OpenEmoji
                | Action::Attach
                | Action::RecordVoice
                | Action::PlayVoiceNote
                | Action::PastePicture
                | Action::CreatePoll
                | Action::OpenStickers
                | Action::Newline
                | Action::ComposeInEditor
                | Action::FocusRoomFilter
        ),
    }
}

fn format_space_hint(count: SpaceUnread, active: bool) -> Option<String> {
    let badge = if count.notifications > 0 && count.mention {
        Some(format!("{} unread · @", count.notifications))
    } else if count.notifications > 0 {
        Some(format!("{} unread", count.notifications))
    } else if count.unread {
        Some("unread".to_owned())
    } else {
        None
    };
    match (badge, active) {
        (Some(b), true) => Some(format!("{b} · current")),
        (Some(b), false) => Some(b),
        (None, true) => Some("current".to_owned()),
        (None, false) => None,
    }
}

fn collect_spaces(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    if ctx.spaces.is_empty() {
        return;
    }
    if let Some((name, can_edit)) = &ctx.space_facts.selected {
        let name = crate::text::truncate(name, 30);
        let info_title = format!("Space info: {name}");
        push_entry(
            out,
            Target::Action(Action::SpaceInfo),
            Category::Space,
            info_title.clone(),
            ctx.keymap.label_for(Action::SpaceInfo).map(str::to_owned),
            info_title,
            &["space settings", "rooms of the space", "space members"],
            true,
            0,
        );
        let add_title = format!("Add a room to {name}…");
        push_entry(
            out,
            Target::Action(Action::Manage(crate::manage::Click::AddRoomToSpace)),
            Category::Space,
            add_title.clone(),
            None,
            add_title,
            &["put a room into the space", "space add room"],
            *can_edit,
            1,
        );
    }
    push_entry(
        out,
        Target::Space(None),
        Category::Space,
        "Space: All rooms",
        format_space_hint(ctx.all_spaces_unread, ctx.all_spaces_active),
        "All rooms",
        &["all spaces", "show all rooms"],
        true,
        3,
    );
    for space in &ctx.spaces {
        let space_alias = format!("space {}", space.name);
        push_entry(
            out,
            Target::Space(Some((space.index, space.id.clone()))),
            Category::Space,
            format!("Space: {}", space.name),
            format_space_hint(space.unread, space.active),
            space.name.clone(),
            &[&space_alias],
            true,
            3,
        );
    }
}

fn collect_rooms(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for room in &ctx.rooms {
        let hint = if room.unread > 0 {
            Some(format!("{} unread", room.unread))
        } else if room.active {
            Some("current".to_owned())
        } else {
            None
        };
        let room_alias = format!("room {}", room.name);
        push_entry(
            out,
            Target::Room(room.id.clone()),
            Category::Room,
            format!("Go to {}", room.name),
            hint,
            room.name.clone(),
            &[&room_alias],
            true,
            2,
        );
    }
}

/// Joining, creating, inviting and leaving: the ways in that have no key of their own.
/// ("New chat or room…" and "Room info" come from the keymap.)
fn collect_room_management(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    use crate::manage::{Click, Stage};
    // Named, so that it is plain which room is meant: with the room list focused it
    // is the one under the cursor, not the open one.
    let (name, kind) = match &ctx.target {
        Some((name, kind)) => (crate::text::truncate(name, 30), Some(*kind)),
        None => ("this room".to_owned(), None),
    };
    let in_room = kind.is_some_and(|k| !k.is_pending());
    let invite_title = format!("Invite someone to {name}…");
    let favourite_title = format!("Favourite on/off for {name}");
    let low_priority_title = format!("Low priority on/off for {name}");
    let leave_title = match kind {
        Some(crate::model::RoomKind::Invite) => format!("Decline the invitation to {name}…"),
        Some(crate::model::RoomKind::Knock) => format!("Withdraw join request for {name}…"),
        _ => format!("Leave {name}…"),
    };
    let entries: [(Action, &str, &[&str], bool); 7] = [
        (
            Action::Manage(Click::Stage(Stage::Browse)),
            "Join a room…",
            &[
                "join by address",
                "matrix.to link",
                "alias",
                "browse public rooms",
                "directory",
                "discover",
                "search rooms",
            ],
            true,
        ),
        (
            Action::Manage(Click::Stage(Stage::Direct)),
            "Start a direct chat…",
            &["message a person", "dm", "private message", "user"],
            true,
        ),
        (
            Action::Manage(Click::Stage(Stage::Create)),
            "Create a room…",
            &["new room", "make a room"],
            true,
        ),
        (
            Action::InviteUser,
            &invite_title,
            &["add a person", "invite user", "invite to this room"],
            in_room,
        ),
        (
            Action::Manage(Click::Favourite),
            &favourite_title,
            &["favorite", "star", "pin room"],
            in_room,
        ),
        (
            Action::Manage(Click::LowPriority),
            &low_priority_title,
            &["low priority", "demote", "quiet"],
            in_room,
        ),
        (
            Action::LeaveRoom,
            &leave_title,
            &[
                "leave room",
                "leave this room",
                "leave chat",
                "part",
                "forget room",
                "withdraw request",
                "cancel request",
            ],
            ctx.target.is_some(),
        ),
    ];
    for (action, title, aliases, enabled) in entries {
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title,
            ctx.keymap.label_for(action).map(str::to_owned),
            title,
            aliases,
            enabled,
            1,
        );
    }
    let facts = &ctx.space_facts;
    let add_title = format!("Add {name} to a space…");
    let mut spaces: Vec<(Action, String, &[&str], bool)> = vec![
        (
            Action::Manage(Click::Stage(Stage::CreateSpace)),
            "Create a space…".to_owned(),
            &["new space", "make a space"],
            true,
        ),
        (
            Action::Manage(Click::AddToSpace),
            add_title,
            &["put in a space", "space"],
            in_room && facts.can_add_room,
        ),
    ];
    if let Some((space, can_edit)) = &facts.selected {
        spaces.push((
            Action::Manage(Click::RemoveFromSpace),
            format!("Remove {name} from {}…", crate::text::truncate(space, 30)),
            &["take out of the space", "space"],
            in_room && facts.in_selected && *can_edit,
        ));
    }
    for (action, title, aliases, enabled) in spaces {
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            enabled,
            1,
        );
    }
}

fn collect_settings(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    struct SettingItem<'a> {
        target: Target,
        title: &'a str,
        hint: Option<String>,
        aliases: &'a [&'a str],
        enabled: bool,
    }

    let switch = |on: bool| if on { "on" } else { "off" }.to_owned();
    let items = [
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Mouse)),
            title: Setting::Mouse.label(),
            hint: Some(switch(ctx.mouse)),
            aliases: &["toggle mouse", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::EscClosesChat)),
            title: Setting::EscClosesChat.label(),
            hint: Some(switch(ctx.esc_closes_chat)),
            aliases: &["escape", "close chat", "no chat open", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TextSize)),
            title: Setting::TextSize.label(),
            hint: Some(format!("{} px", ctx.text_size)),
            aliases: &["font size", "zoom", "pinch", "bigger", "smaller", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::PhoneEnter)),
            title: Setting::PhoneEnter.label(),
            hint: Some(ctx.phone_enter.label().to_owned()),
            aliases: &[
                "phone enter",
                "return key",
                "line break",
                "send on enter",
                "setting",
            ],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::RecordVoice)),
            title: Setting::RecordVoice.label(),
            hint: Some(if !ctx.record_voice_supported {
                "not available".to_owned()
            } else {
                switch(ctx.record_voice)
            }),
            aliases: &["voice", "record", "microphone", "mic", "audio", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::PushWhenClosed)),
            title: Setting::PushWhenClosed.label(),
            hint: Some(ctx.push_when_closed.to_owned()),
            aliases: &[
                "web push",
                "push notifications",
                "background notifications",
                "closed app",
                "setting",
            ],
            enabled: ctx.push_switchable,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::RoomsBar)),
            title: Setting::RoomsBar.label(),
            hint: Some(switch(ctx.rooms_bar)),
            aliases: &["rooms bar", "active rooms", "room list hidden", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TypingNotices)),
            title: Setting::TypingNotices.label(),
            hint: Some(switch(ctx.typing_notices)),
            aliases: &["toggle typing notices", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::DoNotDisturb)),
            title: Setting::DoNotDisturb.label(),
            hint: Some(switch(ctx.do_not_disturb)),
            aliases: &["dnd", "mute notifications", "quiet", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::WindowTitle)),
            title: Setting::WindowTitle.label(),
            hint: Some(switch(ctx.window_title)),
            aliases: if ctx.platform.is_browser() {
                &["tab title", "window title", "unread count", "setting"]
            } else {
                &["window title", "terminal title", "unread count", "setting"]
            },
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Keywords)),
            title: Setting::Keywords.label(),
            hint: None,
            aliases: &[
                "keywords",
                "highlight words",
                "mention words",
                "push rules",
                "setting",
            ],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::ReadReceipts)),
            title: Setting::ReadReceipts.label(),
            hint: Some(switch(ctx.read_receipts)),
            aliases: &["toggle read receipts", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::ReadMarkers)),
            title: Setting::ReadMarkers.label(),
            hint: Some(switch(ctx.read_markers)),
            aliases: &["toggle read markers", "seen by", "who has read", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::RemovePictureMetadata)),
            title: Setting::RemovePictureMetadata.label(),
            hint: Some(switch(ctx.remove_picture_metadata)),
            aliases: &[
                "toggle picture metadata",
                "exif",
                "photo location",
                "gps",
                "privacy",
                "setting",
            ],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::RoomPreviews)),
            title: Setting::RoomPreviews.label(),
            hint: Some(switch(ctx.room_previews)),
            aliases: &["toggle room previews", "latest message", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::LinkPreviews)),
            title: Setting::LinkPreviews.label(),
            hint: Some(ctx.link_previews.label().to_owned()),
            aliases: &["link preview", "url preview", "website preview", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::DateStyle)),
            title: Setting::DateStyle.label(),
            hint: Some(ctx.date_style.label().to_owned()),
            aliases: &[
                "date format",
                "day",
                "timestamp",
                "iso",
                "american",
                "setting",
            ],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::SkinTone)),
            title: Setting::SkinTone.label(),
            hint: Some(ctx.skin_tone.label().to_owned()),
            aliases: &["emoji skin tone", "emoji tone", "hand", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::BigEmoji)),
            title: Setting::BigEmoji.label(),
            hint: Some(switch(ctx.big_emoji)),
            aliases: &["toggle big emoji", "jumbo emoji", "large emoji", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::AnimatedImages)),
            title: Setting::AnimatedImages.label(),
            hint: Some(ctx.animated_images.label().to_owned()),
            aliases: &["gif", "animated gifs", "autoplay", "animation", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Notifications)),
            title: Setting::Notifications.label(),
            hint: Some(
                crate::notify::setting_label(
                    ctx.platform,
                    ctx.notifications,
                    ctx.notification_permission,
                )
                .to_owned(),
            ),
            aliases: if ctx.platform.is_browser() {
                &[
                    "toggle notifications",
                    "alerts",
                    "browser notifications",
                    "allow notifications",
                    "setting",
                ]
            } else {
                &[
                    "toggle notifications",
                    "alerts",
                    "desktop notifications",
                    "setting",
                ]
            },
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::DownloadDir)),
            title: Setting::DownloadDir.label(),
            hint: Some(ctx.download_dir.clone()),
            aliases: &["download directory", "save folder", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::AudioPlayer)),
            title: Setting::AudioPlayer.label(),
            hint: Some(ctx.audio_player.clone()),
            aliases: &["voice messages", "sound", "mpv", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::PlaybackSpeed)),
            title: Setting::PlaybackSpeed.label(),
            hint: Some(match ctx.audio.speed_refused {
                Some(why) => format!("{} ({why})", ctx.audio.speed.label()),
                None => ctx.audio.speed.label().to_owned(),
            }),
            aliases: &[
                "audio speed",
                "speed",
                "voice messages",
                "faster",
                "1.25x",
                "1.5x",
                "2x",
                "setting",
            ],
            enabled: ctx.audio.speed_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::AudioRecorder)),
            title: Setting::AudioRecorder.label(),
            hint: Some(ctx.audio_recorder.clone()),
            aliases: &["voice messages", "microphone", "record", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TranscribeCommand)),
            title: Setting::TranscribeCommand.label(),
            hint: Some(ctx.transcribe_command.clone()),
            aliases: &["speech to text", "whisper", "transcript", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TranscribeModel)),
            title: Setting::TranscribeModel.label(),
            hint: None,
            aliases: &["speech to text", "transcribe", "ggml", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TranslateCommand)),
            title: Setting::TranslateCommand.label(),
            hint: Some(ctx.translate_command.clone()),
            aliases: &["translation", "translator", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::TranslateLanguage)),
            title: Setting::TranslateLanguage.label(),
            hint: Some(ctx.translate_language.clone()),
            aliases: &["translation", "language", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::KeepNotes)),
            title: Setting::KeepNotes.label(),
            hint: Some(switch(ctx.keep_notes)),
            aliases: &["keep translations", "notes file", "transcript", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::SummaryCommand)),
            title: Setting::SummaryCommand.label(),
            hint: Some(ctx.summary_command.clone()),
            aliases: &["catch up", "summarise", "summarize", "llm", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Keys)),
            title: Setting::Keys.label(),
            hint: Some(ctx.keymap.preset_summary()),
            aliases: &["shortcuts", "key bindings", "vim", "preset", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Connection)),
            title: Setting::Connection.label(),
            hint: Some(ctx.connection.to_owned()),
            aliases: &["sync", "status", "offline", "homeserver", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Profile)),
            title: Setting::Profile.label(),
            hint: ctx.own_display_name.clone(),
            aliases: &[
                "own profile",
                "display name",
                "avatar",
                "picture",
                "account",
                "setting",
            ],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::StartVerification),
            title: "Encryption / Verify device",
            hint: Some(ctx.verify_status.to_owned()),
            aliases: &["cross-signing", "verification", "security", "setting"],
            enabled: true,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Sessions)),
            title: "Sessions (devices)",
            hint: None,
            aliases: &[
                "devices",
                "logins",
                "sign out session",
                "rename session",
                "verify session",
                "security",
                "setting",
            ],
            enabled: ctx.connected,
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::AddDevice)),
            title: "Add a device with a QR code…",
            hint: ctx.add_device_refused.map(str::to_owned),
            aliases: &[
                "log in a phone",
                "link a device",
                "new session",
                "qr login",
                "sessions",
            ],
            enabled: ctx.connected && ctx.add_device_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::KeyBackup)),
            title: "Key backup and recovery",
            hint: Some(ctx.backup_status.to_owned()),
            aliases: &[
                "recovery key",
                "key storage",
                "secure backup",
                "encryption",
                "security",
                "setting",
            ],
            enabled: ctx.connected,
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::SetUpRecovery)),
            title: "Set up key backup and recovery…",
            hint: ctx.recovery_set_up_refused.map(str::to_owned),
            aliases: &[
                "recovery key",
                "secure backup",
                "key storage",
                "enable backup",
                "encryption",
            ],
            enabled: ctx.connected && ctx.recovery_set_up_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::ResetRecoveryKey)),
            title: "Reset recovery key…",
            hint: ctx.recovery_reset_refused.map(str::to_owned),
            aliases: &[
                "new recovery key",
                "change recovery key",
                "lost recovery key",
                "encryption",
            ],
            enabled: ctx.connected && ctx.recovery_reset_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Catch)),
            title: "Catch messages while logged out…",
            hint: ctx.catch_refused.map(str::to_owned),
            aliases: &[
                "dehydrated device",
                "missed messages",
                "offline messages",
                "logged out",
                "encryption",
            ],
            enabled: ctx.connected && ctx.catch_refused.is_none(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Export)),
            title: "Export message keys to a file…",
            hint: (!ctx.platform.has_key_files())
                .then(|| "not available in the browser".to_owned()),
            aliases: &["export room keys", "e2e keys", "key file", "encryption"],
            enabled: ctx.connected && ctx.platform.has_key_files(),
        },
        SettingItem {
            target: Target::Action(Action::Devices(crate::devices::Click::Import)),
            title: "Import message keys from a file…",
            hint: (!ctx.platform.has_key_files())
                .then(|| "not available in the browser".to_owned()),
            aliases: &["import room keys", "e2e keys", "key file", "encryption"],
            enabled: ctx.connected && ctx.platform.has_key_files(),
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::IgnoredUsers)),
            title: Setting::IgnoredUsers.label(),
            hint: Some(match ctx.ignored_users {
                0 => "none".to_owned(),
                1 => "1 user".to_owned(),
                n => format!("{n} users"),
            }),
            aliases: &["blocked users", "mute", "safety", "setting"],
            enabled: ctx.connected,
        },
        SettingItem {
            target: Target::Action(Action::Setting(Setting::Logout)),
            title: Setting::Logout.label(),
            hint: ctx.user_id.clone(),
            aliases: &["logout", "sign out", "account", "setting"],
            enabled: ctx.connected,
        },
    ];

    for item in items {
        push_entry(
            out,
            item.target,
            Category::Settings,
            item.title,
            item.hint,
            item.title,
            item.aliases,
            item.enabled,
            3,
        );
    }
}

fn collect_themes(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    for name in &ctx.themes {
        let active = name == &ctx.wanted_theme;
        let is_dark = ctx.theme_dark.as_deref() == Some(name.as_str());
        let is_light = ctx.theme_light.as_deref() == Some(name.as_str());
        let hint = match (active, is_dark, is_light) {
            (true, true, false) => Some("active · dark".to_owned()),
            (true, false, true) => Some("active · light".to_owned()),
            (true, _, _) => Some("active".to_owned()),
            (false, true, true) => Some("dark · light".to_owned()),
            (false, true, false) => Some("dark".to_owned()),
            (false, false, true) => Some("light".to_owned()),
            (false, false, false) => None,
        };
        push_entry(
            out,
            Target::Theme(name.clone()),
            Category::Theme,
            format!("Theme: {name}"),
            hint,
            name.clone(),
            &[],
            true,
            4,
        );
    }
}

fn score_entry(
    entry: &Entry,
    q: &str,
    pattern: &Pattern,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<u32> {
    let subject = &entry.subject;
    let subject_fuzzy = pattern.score(Utf32Str::new(subject, buf), matcher);
    let title_fuzzy = pattern.score(Utf32Str::new(&entry.title_lower, buf), matcher);
    let alias_fuzzy = entry
        .aliases
        .iter()
        .filter_map(|a| pattern.score(Utf32Str::new(a, buf), matcher))
        .max();

    let hint_match = !entry.hint_lower.is_empty() && entry.hint_lower.contains(q);
    let alias_contains = entry.aliases.iter().any(|a| a.contains(q));

    let tier = if subject == q {
        40_000
    } else if subject.starts_with(q) {
        30_000
    } else if subject
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(q))
    {
        24_000
    } else if entry.title_lower.starts_with(q) {
        22_000
    } else if subject.contains(q) {
        16_000
    } else if entry.title_lower.contains(q) {
        14_000
    } else if alias_contains || hint_match {
        10_000
    } else if subject_fuzzy.is_none() && title_fuzzy.is_none() && alias_fuzzy.is_none() {
        return None;
    } else {
        0
    };

    let fuzzy = subject_fuzzy
        .unwrap_or(0)
        .saturating_mul(2)
        .max(title_fuzzy.unwrap_or(0))
        .max(alias_fuzzy.unwrap_or(0));
    // Prefer rooms when the query matches the room name well, so typing e.g. "rust" or
    // "design" brings up the room before incidental command matches.
    let room_bonus = if entry.category == Category::Room
        && (subject == q
            || subject.starts_with(q)
            || subject.contains(q)
            || subject_fuzzy.is_some())
    {
        4_000
    } else {
        0
    };
    let enabled_bonus = if entry.enabled { 1_000 } else { 0 };

    Some(tier + room_bonus + enabled_bonus + fuzzy.min(3_500))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Dir;

    #[test]
    fn what_a_pick_is_about_is_safe_to_show() {
        let pick = Pick::ToSpace {
            room_id: "!rats:example.org".into(),
            room_name: "Ra\u{1b}[2Jts\u{202e}".into(),
            back: None,
        };
        assert_eq!(pick.about(), ("Room: ", "Ra[2Jts".to_owned()));
        assert_eq!(pick.nothing(), "no matching spaces");
    }

    /// They are a part of the room's window, which does not say so in its name. Found on a
    /// phone: nothing came up for any of these.
    #[test]
    fn the_rooms_settings_are_found_by_what_they_are_called() {
        for query in ["room settings", "guest", "access", "public directory"] {
            let mut p = Palette::open(sample_context());
            p.set_query(query.into());
            assert!(
                p.filtered
                    .iter()
                    .any(|at| p.entries[*at].target == Target::Action(Action::RoomInfo)),
                "{query}"
            );
        }
    }

    fn sample_context() -> PaletteContext {
        PaletteContext {
            platform: Platform::Terminal,
            focus: Pane::Composer,
            compose_mode: ComposeMode::Normal,
            in_invite: false,
            in_knock: false,
            thread_open: false,
            has_room: true,
            chat_closed: false,
            viewer_saves: false,
            has_messages: true,
            can_edit_last: true,
            open_unread: Some(false),
            connected: false,
            user_id: None,
            own_display_name: None,
            mouse: true,
            esc_closes_chat: true,
            rooms_bar: true,
            typing_notices: true,
            read_receipts: true,
            do_not_disturb: false,
            window_title: true,
            read_markers: true,
            remove_picture_metadata: false,
            room_previews: true,
            link_previews: crate::config::LinkPreviews::Off,
            date_style: crate::dates::DateStyle::DayMonth,
            skin_tone: crate::emoji::SkinTone::Default,
            big_emoji: true,
            animated_images: crate::config::AnimatedImages::Auto,
            phone_enter: crate::config::PhoneEnter::Newline,
            text_size: crate::config::TEXT_SIZE_DEFAULT,
            notifications: true,
            notification_permission: crate::notify::NotificationPermission::Default,
            download_dir: "~/Downloads".to_owned(),
            audio_player: "auto: mpv".to_owned(),
            audio_recorder: "auto: pw-record + opusenc".to_owned(),
            record_voice: false,
            record_voice_supported: false,
            record_refused: None,
            push_when_closed: "not available",
            push_switchable: false,
            summary_command: "not set".to_owned(),
            no_summary: Some("set summary_command first"),
            recording: false,
            can_play_voice_note: false,
            playing_voice_note: false,
            audio: AudioCaps::default(),
            notes: NoteCaps::default(),
            transcribe_command: "auto: whisper-cli".to_owned(),
            translate_command: "(not set)".to_owned(),
            translate_language: "en".to_owned(),
            keep_notes: false,
            connection: "demo data",
            verify_status: "unknown",
            backup_status: "unknown",
            recovery_set_up_refused: Some("status not known yet"),
            recovery_reset_refused: Some("status not known yet"),
            catch_refused: Some("status not known yet"),
            add_device_refused: None,
            ignored_users: 0,
            target: Some(("rust".to_owned(), crate::model::RoomKind::Room)),
            update_offer: false,
            has_crash_note: false,
            notice_waits: false,
            worker_can_restart: false,
            can_open_call: false,
            ringing_call: false,
            identity: None,
            own_replaced: false,
            has_last_room: false,
            has_successor: false,
            has_predecessor: false,
            wanted_theme: "rat-dark".to_owned(),
            theme_dark: None,
            theme_light: None,
            themes: vec![
                "rat-dark".to_owned(),
                "gruvbox-dark".to_owned(),
                "nord".to_owned(),
            ],
            filter_unread: false,
            filter_people: false,
            all_spaces_unread: SpaceUnread::default(),
            all_spaces_active: true,
            spaces: Vec::new(),
            space_facts: SpaceFacts::default(),
            rooms: vec![
                RoomItem {
                    id: "!rust:x".to_owned(),
                    name: "rust".to_owned(),
                    unread: 0,
                    active: true,
                },
                RoomItem {
                    id: "!rat:x".to_owned(),
                    name: "matrix-rat".to_owned(),
                    unread: 0,
                    active: false,
                },
                RoomItem {
                    id: "!bob:x".to_owned(),
                    name: "bob".to_owned(),
                    unread: 2,
                    active: false,
                },
                RoomItem {
                    id: "!design:x".to_owned(),
                    name: "design".to_owned(),
                    unread: 5,
                    active: false,
                },
            ],
            selection: MessageCaps::default(),
            keymap: keymap::Keymap::default(),
        }
    }

    #[test]
    fn the_palette_and_what_it_is_made_of_keep_names_and_ids_out_of_debug() {
        let mut ctx = sample_context();
        ctx.connected = true;
        ctx.user_id = Some("@alice:secret.example.org".into());
        ctx.own_display_name = Some("Alice Secret".into());
        ctx.download_dir = "/home/alice/secret-downloads".into();
        ctx.wanted_theme = "alice-secret-theme".into();
        ctx.theme_dark = Some("alice-secret-dark".into());
        ctx.theme_light = Some("alice-secret-light".into());
        ctx.themes.push("alice-secret-theme".into());
        ctx.target = Some(("Secret Room".into(), crate::model::RoomKind::Room));
        ctx.rooms.push(RoomItem {
            id: "!secret-room:example.org".into(),
            name: "Secret Room".into(),
            unread: 1,
            active: false,
        });
        ctx.spaces.push(SpaceItem {
            index: 0,
            id: "!secret-space:example.org".into(),
            name: "Secret Space".into(),
            unread: SpaceUnread::default(),
            active: false,
        });
        ctx.space_facts.selected = Some(("Secret Space".into(), true));
        ctx.skin_tone = crate::emoji::SkinTone::MediumDark;
        let mut palette = Palette::open(ctx.clone());
        palette.query.set("secret");
        let forward = Palette::open_forward(
            &ctx.rooms,
            ForwardTarget {
                from_room_id: "!secret-room:example.org".into(),
                event_id: "$secret-event:example.org".into(),
                preview: "the secret plans".into(),
            },
        );
        // Entries for the secret room, space and theme are there, and say nothing.
        let entries: Vec<String> = palette.entries.iter().map(|e| format!("{e:?}")).collect();
        assert!(entries.iter().any(|e| e.contains("Room")));
        assert!(entries.iter().any(|e| e.contains("Space")));
        assert!(entries.iter().any(|e| e.contains("Theme")));
        let shown = format!(
            "{ctx:?} {palette:?} {forward:?} {entries:?} {:?} {:?}",
            ctx.rooms, ctx.spaces
        );
        for private in ["secret", "Secret", "alice", "Alice", "/home", "MediumDark"] {
            assert!(!shown.contains(private), "{private} in {shown}");
        }
        assert!(shown.contains("skin_tone_set: true"), "{shown}");
    }

    #[test]
    fn includes_all_entry_sources_and_excludes_cursor_noise() {
        let p = Palette::open(sample_context());
        let titles: Vec<&str> = p.entries.iter().map(|e| e.title.as_str()).collect();
        // Actions
        assert!(titles.contains(&"Settings"));
        assert!(titles.contains(&"Find a room"));
        assert!(titles.contains(&"Reply to selected message"));
        // Movement/cursor noise and room-stepping actions are excluded.
        assert!(!p.entries.iter().any(|e| matches!(
            e.target,
            Target::Action(
                Action::OpenPalette
                    | Action::FocusNext
                    | Action::FocusPrev
                    | Action::FocusDir(Dir::Left)
                    | Action::PageUp
                    | Action::SidebarUp
                    | Action::SelectOlder
                    | Action::RoomPrev
                    | Action::RoomNext
                    | Action::Send
            )
        )));
        // "Line break" is offered where the composer has the focus (sample_context).
        assert_eq!(
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::Newline))
                .count(),
            1
        );
        // Deduplication: ToggleHelp once as Action, Open once, FocusRoomFilter once.
        assert_eq!(
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::ToggleHelp))
                .count(),
            1
        );
        assert_eq!(
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::Open))
                .count(),
            1
        );
        assert_eq!(
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::FocusRoomFilter))
                .count(),
            1
        );
        // Thread, attach, rooms, settings, themes
        assert!(titles.contains(&"Open the message's thread"));
        assert!(titles.contains(&"Close thread"));
        assert!(titles.contains(&"Attach a file"));
        assert!(titles.contains(&"Go to bob"));
        assert!(titles.contains(&"Theme: nord"));
        assert!(titles.contains(&"Mouse"));
        assert!(titles.contains(&"Typing notices"));
        assert!(titles.contains(&"Read receipts"));
        assert!(titles.contains(&"Notifications"));
        assert!(titles.contains(&"Download folder"));
        assert!(titles.contains(&"Key bindings"));
        assert!(titles.contains(&"Encryption / Verify device"));
        assert!(titles.contains(&"Log out"));
    }

    /// "Line break" is in the palette only while the composer has the text focus: with
    /// a phone's keyboard up that is the way to it (a long press there is the system's).
    #[test]
    fn line_break_is_offered_only_while_the_composer_has_the_focus() {
        let line_break = |ctx: PaletteContext| {
            let p = Palette::open(ctx);
            let entries: Vec<&Entry> = p
                .entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::Newline))
                .collect();
            let hint = entries.first().and_then(|e| e.hint.clone());
            let title = entries.first().map(|e| e.title.clone());
            (entries.len(), title, hint, {
                let mut p = p;
                p.query.set("line");
                p.on_query_changed();
                p.filtered
                    .first()
                    .map(|&i| p.entries[i].target == Target::Action(Action::Newline))
            })
        };
        let mut ctx = sample_context();
        ctx.platform = Platform::Browser;
        let (count, title, hint, first) = line_break(ctx.clone());
        assert_eq!(count, 1);
        assert_eq!(title.as_deref(), Some("Line break"));
        assert_eq!(hint.as_deref(), Some("Alt-Enter"));
        assert_eq!(first, Some(true), "\"line\" finds it first");

        let mut terminal = sample_context();
        terminal.platform = Platform::Terminal;
        let (count, _, hint, _) = line_break(terminal);
        assert_eq!(count, 1);
        assert_eq!(hint.as_deref(), Some("Shift-Enter"));

        for (focus, has_room, chat_closed) in [
            (Pane::Timeline, true, false),
            (Pane::Sidebar, true, false),
            (Pane::Composer, false, false),
            (Pane::Composer, true, true),
        ] {
            let mut ctx = ctx.clone();
            ctx.focus = focus;
            ctx.has_room = has_room;
            ctx.chat_closed = chat_closed;
            let (count, ..) = line_break(ctx);
            assert_eq!(count, 0, "{focus:?} room={has_room} closed={chat_closed}");
        }
    }

    /// A send of ours whose file was lost: no "Try sending again" and no Reply, which
    /// could not help; a failed one that can be tried again keeps it.
    #[test]
    fn a_lost_send_is_not_tried_again() {
        let mut ctx = sample_context();
        ctx.focus = Pane::Timeline;
        ctx.selection = MessageCaps {
            has_selection: true,
            own: true,
            failed_retry: true,
            ..MessageCaps::default()
        };
        assert!(action_enabled(Action::Reply, &ctx));
        assert_eq!(
            action_meta(Action::Reply, "Reply", &ctx).0,
            "Try sending again"
        );
        ctx.selection.failed_retry = false;
        ctx.selection.send_lost = true;
        assert!(!action_enabled(Action::Reply, &ctx));
        assert_eq!(action_meta(Action::Reply, "Reply", &ctx).0, "Reply");
        let p = Palette::open(ctx);
        assert!(
            !p.entries
                .iter()
                .any(|entry| entry.enabled && entry.title.contains("Try sending again")),
            "no retry offered"
        );
    }

    /// The picture viewer's picture (one of the gallery's, say) is saved and opened
    /// elsewhere with no message selected and no chat open; the rest about the chat
    /// stays off.
    #[test]
    fn the_viewers_picture_is_saved_with_no_chat_open() {
        let mut ctx = sample_context();
        ctx.chat_closed = true;
        ctx.selection = MessageCaps::default();
        for viewer_saves in [false, true] {
            ctx.viewer_saves = viewer_saves;
            for action in [Action::Save, Action::OpenExternal] {
                assert_eq!(
                    action_enabled(action, &ctx),
                    viewer_saves,
                    "{action:?} viewer={viewer_saves}"
                );
            }
            assert!(!action_enabled(Action::Reply, &ctx));
        }
    }

    /// The jumps to either end have Vim keys only: listed once without them, and once,
    /// with the key, under the Vim preset.
    #[test]
    fn the_jumps_to_either_end_are_listed_once_with_their_vim_keys() {
        for (preset, keys) in [
            (keymap::Preset::Default, [None, None, None]),
            (keymap::Preset::Vim, [Some("g"), Some("g"), Some("G")]),
        ] {
            let mut ctx = sample_context();
            ctx.keymap = keymap::Keymap::from_preset(preset);
            let p = Palette::open(ctx);
            for (action, key) in [
                Action::JumpToOldest,
                Action::SidebarTop,
                Action::SidebarBottom,
            ]
            .into_iter()
            .zip(keys)
            {
                let listed: Vec<&Entry> = p
                    .entries
                    .iter()
                    .filter(|e| e.target == Target::Action(action))
                    .collect();
                assert_eq!(listed.len(), 1, "{preset:?} {action:?}");
                assert_eq!(listed[0].hint.as_deref(), key, "{preset:?} {action:?}");
            }
        }
    }

    #[test]
    fn empty_query_places_enabled_actions_and_rooms_ahead_of_disabled_entries() {
        let mut ctx = sample_context();
        ctx.focus = Pane::Timeline;
        ctx.selection = MessageCaps {
            has_selection: true,
            can_edit: false,
            can_copy: true,
            can_save: false,
            can_open: false,
            can_open_thread: true,
            can_jump_to_reply: false,
            failed_retry: false,
            ..MessageCaps::default()
        };
        let p = Palette::open(ctx);
        let first_disabled = p
            .filtered
            .iter()
            .position(|&i| !p.entries[i].enabled)
            .expect("some actions are disabled");
        assert!(
            p.filtered[first_disabled..]
                .iter()
                .all(|&i| !p.entries[i].enabled)
        );
        // Contextual enabled Timeline actions come first.
        let top_titles: Vec<&str> = p.filtered[..5]
            .iter()
            .map(|&i| p.entries[i].title.as_str())
            .collect();
        assert!(top_titles.contains(&"Reply to selected message"));
        assert!(top_titles.contains(&"React with an emoji"));
        assert!(top_titles.contains(&"Copy text"));
        assert!(top_titles.contains(&"Open the message's thread"));
    }

    /// "Delete with a reason…" is there when Delete is, for our own messages only: we
    /// delete someone else's message with a reason by Delete already.
    #[test]
    fn delete_with_a_reason_is_for_our_own_messages() {
        let enabled = |selection: MessageCaps, action: Action| -> bool {
            let mut ctx = sample_context();
            ctx.focus = Pane::Timeline;
            ctx.selection = selection;
            let p = Palette::open(ctx);
            p.entries
                .iter()
                .find(|e| e.target == Target::Action(action))
                .expect("entry present")
                .enabled
        };
        let ours = MessageCaps {
            has_selection: true,
            own: true,
            can_redact: true,
            ..MessageCaps::default()
        };
        assert!(enabled(ours, Action::DeleteWithReason));
        let theirs = MessageCaps { own: false, ..ours };
        assert!(enabled(theirs, Action::Delete));
        assert!(!enabled(theirs, Action::DeleteWithReason));
        // Not deletable (deleted, unsent, nothing selected): neither.
        let deleted = MessageCaps {
            can_redact: false,
            ..ours
        };
        assert!(!enabled(deleted, Action::Delete));
        assert!(!enabled(deleted, Action::DeleteWithReason));
        assert!(!enabled(MessageCaps::default(), Action::DeleteWithReason));
        // Found by what it does.
        let mut ctx = sample_context();
        ctx.selection = ours;
        let mut p = Palette::open(ctx);
        p.set_query("delete with a reason".into());
        assert_eq!(
            p.entry_at(0).map(|e| &e.target),
            Some(&Target::Action(Action::DeleteWithReason))
        );
    }

    #[test]
    fn thread_attach_and_save_availability_follow_context() {
        let enabled = |p: &Palette, action: Action| -> bool {
            p.entries
                .iter()
                .find(|e| e.target == Target::Action(action))
                .expect("entry present")
                .enabled
        };

        let mut ctx = sample_context();
        let p = Palette::open(ctx.clone());
        assert!(!enabled(&p, Action::CloseThread));
        assert!(!enabled(&p, Action::OpenThread));
        assert!(!enabled(&p, Action::Save));
        assert!(enabled(&p, Action::Attach));

        // Inside a thread: CloseThread is enabled and ranked at top; OpenThread is disabled.
        ctx.thread_open = true;
        ctx.selection.has_selection = true;
        ctx.selection.can_save = true;
        ctx.selection.can_open_thread = false;
        let p = Palette::open(ctx.clone());
        assert!(enabled(&p, Action::CloseThread));
        assert!(!enabled(&p, Action::OpenThread));
        assert!(enabled(&p, Action::Save));
        assert_eq!(
            p.entry_at(0).map(|e| &e.target),
            Some(&Target::Action(Action::CloseThread))
        );

        // Recording is offered as attaching is, where the machine can record; where it
        // cannot, the entry is greyed and says why.
        assert!(enabled(&p, Action::RecordVoice));
        let title = |p: &Palette| -> String {
            p.entries
                .iter()
                .find(|e| e.target == Target::Action(Action::RecordVoice))
                .expect("entry present")
                .title
                .clone()
        };
        assert_eq!(title(&p), "Record a voice message");
        ctx.record_refused = Some("no microphone found");
        let p = Palette::open(ctx.clone());
        assert!(!enabled(&p, Action::RecordVoice));
        assert_eq!(title(&p), "Record a voice message (no microphone found)");
        ctx.record_refused = None;

        // While a recording runs, the entry says "Stop recording" and stays enabled
        // even if the recorder became unavailable or Edit mode is set.
        ctx.recording = true;
        ctx.record_refused = Some("no microphone found");
        ctx.compose_mode = ComposeMode::Edit(0);
        let p = Palette::open(ctx.clone());
        assert!(enabled(&p, Action::RecordVoice));
        assert_eq!(title(&p), "Stop recording");
        ctx.recording = false;
        ctx.record_refused = None;
        ctx.compose_mode = ComposeMode::Normal;

        // Waiting voice note playback follows context and flips label while playing.
        assert!(!enabled(&p, Action::PlayVoiceNote));
        ctx.can_play_voice_note = true;
        let p = Palette::open(ctx.clone());
        assert!(enabled(&p, Action::PlayVoiceNote));
        let voice_play_title = |p: &Palette| -> String {
            p.entries
                .iter()
                .find(|e| e.target == Target::Action(Action::PlayVoiceNote))
                .expect("entry present")
                .title
                .clone()
        };
        assert_eq!(voice_play_title(&p), "Listen to waiting voice message");
        ctx.can_play_voice_note = false;
        ctx.playing_voice_note = true;
        let p = Palette::open(ctx.clone());
        assert!(enabled(&p, Action::PlayVoiceNote));
        assert_eq!(voice_play_title(&p), "Stop waiting voice message");
        ctx.playing_voice_note = false;

        // Editing disables Attach; invite rooms also disable Attach.
        ctx.thread_open = false;
        ctx.compose_mode = ComposeMode::Edit(0);
        let p = Palette::open(ctx.clone());
        assert!(!enabled(&p, Action::Attach));
        assert!(!enabled(&p, Action::RecordVoice));

        ctx.compose_mode = ComposeMode::Normal;
        ctx.in_invite = true;
        let p = Palette::open(ctx);
        assert!(!enabled(&p, Action::Attach));
    }

    #[test]
    fn room_queries_rank_matching_room_first() {
        let mut p = Palette::open(sample_context());
        p.set_query("design".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Go to design")
        );

        p.set_query("matrix".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Go to matrix-rat")
        );

        p.set_query("bob".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Go to bob")
        );
    }

    #[test]
    fn fuzzy_query_matches_themes_settings_and_key_hints() {
        let mut p = Palette::open(sample_context());
        p.set_query("gruv".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Theme: gruvbox-dark")
        );

        p.set_query("receipts".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Read receipts")
        );

        p.set_query("logout".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Log out")
        );
        assert!(!p.selected_entry().unwrap().enabled);

        p.set_query("ctrl-k".into());
        assert_eq!(
            p.selected_entry().map(|e| e.title.as_str()),
            Some("Find a room")
        );
    }

    #[test]
    fn step_and_scroll_clamp_to_bounds() {
        let mut p = Palette::open(sample_context());
        p.rows = 5;
        p.step(-10);
        assert_eq!(p.selected, 0);
        p.step(10_000);
        assert_eq!(p.selected, p.filtered.len() - 1);

        p.set_query("zzzz_unlikely".into());
        assert!(p.filtered.is_empty());
        p.step(1);
        p.scroll_by(5);
        assert!(p.selected_entry().is_none());
    }

    #[test]
    fn no_spurious_cross_field_fuzzy_matches() {
        let mut p = Palette::open(sample_context());
        p.set_query("rat".into());
        let titles: Vec<&str> = p
            .filtered
            .iter()
            .map(|&i| p.entries[i].title.as_str())
            .collect();
        assert!(titles.contains(&"Go to matrix-rat"));
        assert!(titles.contains(&"Theme: rat-dark"));
        assert!(!titles.contains(&"Go to rust"));
        assert!(!titles.contains(&"Room list"));
        assert!(!titles.contains(&"Emoji picker"));
    }

    #[test]
    fn room_entries_name_their_room_and_follow_what_it_is() {
        let title = |palette: &Palette, start: &str| {
            let entry = palette
                .entries
                .iter()
                .find(|e| e.title.starts_with(start))
                .unwrap_or_else(|| panic!("no entry starts with {start:?}"));
            (entry.title.clone(), entry.enabled)
        };
        // A room: everything is on, and says which room.
        let palette = Palette::open(sample_context());
        assert_eq!(title(&palette, "Leave"), ("Leave rust…".to_owned(), true));
        assert_eq!(
            title(&palette, "Invite someone"),
            ("Invite someone to rust…".to_owned(), true)
        );
        assert!(title(&palette, "Favourite on/off for rust").1);
        assert!(title(&palette, "Low priority on/off for rust").1);
        assert!(title(&palette, "Room info").1);
        // An invitation can be looked at and declined, nothing else.
        let mut ctx = sample_context();
        ctx.target = Some(("Party".to_owned(), crate::model::RoomKind::Invite));
        let palette = Palette::open(ctx);
        assert_eq!(
            title(&palette, "Decline"),
            ("Decline the invitation to Party…".to_owned(), true)
        );
        assert!(!title(&palette, "Invite someone to Party").1);
        assert!(!title(&palette, "Favourite on/off for Party").1);
        assert!(!title(&palette, "Low priority on/off for Party").1);
        assert!(title(&palette, "Room info").1);
        // A pending knock can be looked at and withdrawn, nothing else.
        let mut ctx = sample_context();
        ctx.target = Some(("Club".to_owned(), crate::model::RoomKind::Knock));
        let palette = Palette::open(ctx);
        assert_eq!(
            title(&palette, "Withdraw join request"),
            ("Withdraw join request for Club…".to_owned(), true)
        );
        assert!(!title(&palette, "Invite someone to Club").1);
        assert!(title(&palette, "Room info").1);
        // No room to act on (even with one open behind a filtered list): all off.
        let mut ctx = sample_context();
        ctx.target = None;
        let palette = Palette::open(ctx);
        for start in [
            "Leave",
            "Invite someone",
            "Favourite on/off",
            "Low priority on/off",
            "Room info",
        ] {
            assert!(!title(&palette, start).1, "{start}");
        }
        // The ways to a new chat or room need no room at all.
        for start in [
            "Join a room",
            "Start a direct chat",
            "Create a room",
            "New chat or room",
        ] {
            assert!(title(&palette, start).1, "{start}");
        }
        // A long name does not push the rest of the row out.
        let mut ctx = sample_context();
        ctx.target = Some(("x".repeat(200), crate::model::RoomKind::Room));
        let palette = Palette::open(ctx);
        assert!(title(&palette, "Leave").0.chars().count() < 50);
    }

    #[test]
    fn spaces_and_filter_entries_reflect_state_and_counts() {
        let mut ctx = sample_context();
        ctx.filter_unread = true;
        ctx.filter_people = false;
        ctx.all_spaces_unread = SpaceUnread {
            unread: true,
            notifications: 7,
            mention: false,
        };
        ctx.all_spaces_active = false;
        ctx.spaces = vec![
            SpaceItem {
                index: 0,
                id: "!work:x".into(),
                name: "Work".into(),
                unread: SpaceUnread {
                    unread: true,
                    notifications: 5,
                    mention: true,
                },
                active: true,
            },
            SpaceItem {
                index: 1,
                id: "!fun:x".into(),
                name: "Work › Fun".into(),
                unread: SpaceUnread {
                    unread: true,
                    notifications: 0,
                    mention: false,
                },
                active: false,
            },
        ];

        let p = Palette::open(ctx);
        let unread_entry = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::FilterUnread))
            .unwrap();
        assert_eq!(unread_entry.title, "Filter: Unread only (on)");
        let people_entry = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::FilterPeople))
            .unwrap();
        assert_eq!(people_entry.title, "Filter: People only");

        let all_space = p
            .entries
            .iter()
            .find(|e| e.target == Target::Space(None))
            .unwrap();
        assert_eq!(all_space.category, Category::Space);
        assert_eq!(all_space.hint.as_deref(), Some("7 unread"));

        let work = p
            .entries
            .iter()
            .find(|e| e.target == Target::Space(Some((0, "!work:x".into()))))
            .unwrap();
        assert_eq!(work.hint.as_deref(), Some("5 unread · @ · current"));

        let fun = p
            .entries
            .iter()
            .find(|e| e.target == Target::Space(Some((1, "!fun:x".into()))))
            .unwrap();
        assert_eq!(fun.hint.as_deref(), Some("unread"));
    }

    #[test]
    fn withdraw_knock_is_listed_once_whether_bound_or_not() {
        let count_withdraw = |p: &Palette| -> Vec<(Option<String>, bool, u8)> {
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(Action::WithdrawKnock))
                .map(|e| (e.hint.clone(), e.enabled, e.empty_group))
                .collect()
        };

        let mut ctx = sample_context();
        ctx.in_knock = true;
        assert_eq!(
            count_withdraw(&Palette::open(ctx.clone())),
            vec![(None, true, 0)]
        );

        let (code, mods) = keymap::parse_key(keymap::Context::Global, "F10").unwrap();
        ctx.keymap
            .apply_rebind(keymap::Context::Global, Action::WithdrawKnock, code, mods);
        assert_eq!(
            count_withdraw(&Palette::open(ctx.clone())),
            vec![(Some("F10".to_owned()), true, 0)]
        );

        ctx.in_knock = false;
        assert_eq!(
            count_withdraw(&Palette::open(ctx)),
            vec![(Some("F10".to_owned()), false, 5)]
        );
    }

    #[test]
    fn bound_leave_invite_and_cancel_compose_stay_single_and_follow_state() {
        let entries_of = |p: &Palette, action: Action| -> Vec<(String, Option<String>, bool)> {
            p.entries
                .iter()
                .filter(|e| e.target == Target::Action(action))
                .map(|e| (e.title.clone(), e.hint.clone(), e.enabled))
                .collect()
        };

        let mut ctx = sample_context();
        let (f8, m8) = keymap::parse_key(keymap::Context::Global, "F8").unwrap();
        let (f9, m9) = keymap::parse_key(keymap::Context::Global, "F9").unwrap();
        let (f10, m10) = keymap::parse_key(keymap::Context::Composer, "F10").unwrap();
        ctx.keymap
            .apply_rebind(keymap::Context::Global, Action::LeaveRoom, f8, m8);
        ctx.keymap
            .apply_rebind(keymap::Context::Global, Action::InviteUser, f9, m9);
        ctx.keymap
            .apply_rebind(keymap::Context::Composer, Action::CancelCompose, f10, m10);

        // Joined room, normal compose: Leave and Invite appear once with their key;
        // CancelCompose is absent and disabled.
        let p = Palette::open(ctx.clone());
        assert_eq!(
            entries_of(&p, Action::LeaveRoom),
            vec![("Leave rust…".to_owned(), Some("F8".to_owned()), true)]
        );
        assert_eq!(
            entries_of(&p, Action::InviteUser),
            vec![(
                "Invite someone to rust…".to_owned(),
                Some("F9".to_owned()),
                true
            )]
        );
        assert!(entries_of(&p, Action::CancelCompose).is_empty());
        assert!(action_enabled(Action::LeaveRoom, &ctx));
        assert!(action_enabled(Action::InviteUser, &ctx));
        assert!(!action_enabled(Action::CancelCompose, &ctx));

        // Pending invite + replying: Invite is disabled, Leave stays enabled (decline),
        // CancelCompose appears once as "Cancel reply".
        let mut invite = ctx.clone();
        invite.target = Some(("Party".to_owned(), crate::model::RoomKind::Invite));
        invite.compose_mode = ComposeMode::Reply(0);
        let p = Palette::open(invite.clone());
        assert_eq!(
            entries_of(&p, Action::LeaveRoom),
            vec![(
                "Decline the invitation to Party…".to_owned(),
                Some("F8".to_owned()),
                true
            )]
        );
        assert_eq!(
            entries_of(&p, Action::InviteUser),
            vec![(
                "Invite someone to Party…".to_owned(),
                Some("F9".to_owned()),
                false
            )]
        );
        assert_eq!(
            entries_of(&p, Action::CancelCompose),
            vec![("Cancel reply".to_owned(), Some("F10".to_owned()), true)]
        );
        assert!(action_enabled(Action::LeaveRoom, &invite));
        assert!(!action_enabled(Action::InviteUser, &invite));
        assert!(action_enabled(Action::CancelCompose, &invite));

        // Pending knock + editing: Invite stays disabled; CancelCompose appears once as
        // "Cancel edit".
        let mut knock = ctx.clone();
        knock.target = Some(("Club".to_owned(), crate::model::RoomKind::Knock));
        knock.compose_mode = ComposeMode::Edit(0);
        let p = Palette::open(knock.clone());
        assert_eq!(
            entries_of(&p, Action::InviteUser),
            vec![(
                "Invite someone to Club…".to_owned(),
                Some("F9".to_owned()),
                false
            )]
        );
        assert_eq!(
            entries_of(&p, Action::CancelCompose),
            vec![("Cancel edit".to_owned(), Some("F10".to_owned()), true)]
        );
        assert!(!action_enabled(Action::InviteUser, &knock));
        assert!(action_enabled(Action::CancelCompose, &knock));

        // No target room: Leave and Invite both appear once and are disabled.
        let mut none = ctx;
        none.target = None;
        let p = Palette::open(none.clone());
        assert_eq!(
            entries_of(&p, Action::LeaveRoom),
            vec![("Leave this room…".to_owned(), Some("F8".to_owned()), false)]
        );
        assert_eq!(
            entries_of(&p, Action::InviteUser),
            vec![(
                "Invite someone to this room…".to_owned(),
                Some("F9".to_owned()),
                false
            )]
        );
        assert!(entries_of(&p, Action::CancelCompose).is_empty());
        assert!(!action_enabled(Action::LeaveRoom, &none));
        assert!(!action_enabled(Action::InviteUser, &none));
        assert!(!action_enabled(Action::CancelCompose, &none));
    }

    #[test]
    fn context_menu_is_greyed_on_timeline_without_selection_and_audio_stop_matches_label() {
        let mut ctx = sample_context();
        ctx.focus = Pane::Timeline;
        ctx.selection.has_selection = false;
        let p = Palette::open(ctx.clone());
        let menu = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::ContextMenu))
            .expect("ContextMenu present");
        assert!(!menu.enabled);
        assert!(menu.title.contains("no message is selected"));
        assert!(!p.audio_is_stop);

        // Selecting a message or focusing another pane re-enables ContextMenu cleanly.
        let mut selected = ctx.clone();
        selected.selection.has_selection = true;
        let p = Palette::open(selected);
        let menu = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::ContextMenu))
            .expect("ContextMenu present");
        assert!(menu.enabled);
        assert!(!menu.title.contains("no message is selected"));

        let mut sidebar = ctx.clone();
        sidebar.focus = Pane::Sidebar;
        let p = Palette::open(sidebar);
        let menu = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::ContextMenu))
            .expect("ContextMenu present");
        assert!(menu.enabled);

        // `audio_is_stop` mirrors the "Stop audio" label (active && (selected || !can_play)).
        let mut playing_no_can_play = ctx.clone();
        playing_no_can_play.audio.active = true;
        playing_no_can_play.audio.can_play = false;
        let p = Palette::open(playing_no_can_play);
        assert!(p.audio_is_stop);
        let play = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::PlayAudio))
            .expect("PlayAudio present");
        assert_eq!(play.title, "Stop audio");

        let mut playing_other_can_play = ctx;
        playing_other_can_play.audio.active = true;
        playing_other_can_play.audio.can_play = true;
        playing_other_can_play.audio.selected = false;
        let p = Palette::open(playing_other_can_play);
        assert!(!p.audio_is_stop);
        let play = p
            .entries
            .iter()
            .find(|e| e.target == Target::Action(Action::PlayAudio))
            .expect("PlayAudio present");
        assert_eq!(play.title, "Play voice or audio message");
    }
}
