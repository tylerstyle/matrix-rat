//! Which key does what: the presets and what the config changes in them, put together in
//! `Keymap`, which the app asks for each key and for the label of an action's key. The table of
//! actions that a key can be bound to stands here as well.

// Text here comes from others: it is cut with `get`, `split_once` and the like, which
// cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

use std::borrow::Cow;

use crate::action::{Action, Dir, Pane};
use crate::config::{Config, RawKeyConfig, RawKeyValue};
use crate::input::{KeyCode, KeyEvent, KeyModifiers};
use KeyCode::Char;
use defaults::{ALT, CTRL, bind};

mod defaults;
mod editor;
mod key_text;

pub use defaults::{DEFAULT, VIM_EXTRA};
pub use editor::{Editor, EditorButton, EditorStage, persist_overrides};
pub use key_text::{format_config_key, format_label, from_key_event, normalize, parse_key};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Context {
    Global,
    Sidebar,
    Timeline,
    Composer,
}

impl Context {
    pub const ALL: [Context; 4] = [
        Context::Global,
        Context::Sidebar,
        Context::Timeline,
        Context::Composer,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Context::Global => "Everywhere",
            Context::Sidebar => "Room list",
            Context::Timeline => "Messages",
            Context::Composer => "Composer",
        }
    }

    pub fn config_name(self) -> &'static str {
        match self {
            Context::Global => "global",
            Context::Sidebar => "sidebar",
            Context::Timeline => "timeline",
            Context::Composer => "composer",
        }
    }

    pub fn from_config_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "global" => Some(Context::Global),
            "sidebar" => Some(Context::Sidebar),
            "timeline" => Some(Context::Timeline),
            "composer" => Some(Context::Composer),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Preset {
    #[default]
    Default,
    Vim,
}

impl Preset {
    pub const ALL: [Preset; 2] = [Preset::Default, Preset::Vim];

    pub fn name(self) -> &'static str {
        match self {
            Preset::Default => "default",
            Preset::Vim => "vim",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "default" => Some(Preset::Default),
            "vim" => Some(Preset::Vim),
            _ => None,
        }
    }

    pub fn step(self, delta: isize) -> Self {
        let len = Self::ALL.len() as isize;
        let idx = Self::ALL.iter().position(|p| *p == self).unwrap_or(0) as isize;
        Self::ALL[(idx + delta).rem_euclid(len) as usize]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionSpec {
    pub action: Action,
    pub name: &'static str,
    pub default_context: Context,
    pub description: &'static str,
}

macro_rules! action_table {
    ($( Action::$variant:ident $( ( $arg:path ) )? => ($name:literal, $ctx:expr, $desc:literal) ),* $(,)?) => {
        /// Every user-bindable action, derived once from `Action` so config names, help text,
        /// editor rows, and documentation share a single source of truth.
        pub const ACTIONS: &[ActionSpec] = &[
            $(
                ActionSpec {
                    action: Action::$variant $( ( $arg ) )?,
                    name: $name,
                    default_context: $ctx,
                    description: $desc,
                },
            )*
        ];

        /// Returns metadata for any key-bindable `Action`, or `None` for modal/click-only actions.
        pub fn action_spec(action: Action) -> Option<ActionSpec> {
            match action {
                $(
                    Action::$variant $( ( $arg ) )? => Some(ActionSpec {
                        action: Action::$variant $( ( $arg ) )?,
                        name: $name,
                        default_context: $ctx,
                        description: $desc,
                    }),
                )*
                Action::LoginSubmit
                | Action::LoginBrowser
                | Action::LoginQr
                | Action::LoginLogout
                | Action::LoginRetry
                | Action::RecoverySubmit
                | Action::CloseModal
                | Action::Verify(_)
                | Action::Manage(_)
                | Action::Devices(_)
                | Action::Identity(_)
                | Action::OpenRoom(_)
                | Action::SelectTheme(_)
                | Action::Setting(_)
                | Action::SeekAudio(Dir::Up | Dir::Down)
                | Action::ShowCrashNote
                | Action::ReadNotice
                | Action::RestartWorker
                | Action::ApplyUpdate => None,
            }
        }
    };
}

action_table! {
    Action::Quit => ("quit", Context::Global, "Quit"),
    Action::Suspend => ("suspend", Context::Global, "Suspend to the shell"),
    Action::FocusNext => ("focus_next", Context::Global, "Next pane"),
    Action::FocusPrev => ("focus_prev", Context::Global, "Previous pane"),
    Action::Focus(Pane::Sidebar) => ("focus_sidebar", Context::Global, "Room list"),
    Action::Focus(Pane::Timeline) => ("focus_timeline", Context::Global, "Messages"),
    Action::Focus(Pane::Composer) => ("focus_composer", Context::Global, "Composer"),
    Action::FocusDir(Dir::Left) => ("focus_left", Context::Global, "Go to the room list"),
    Action::FocusDir(Dir::Right) => ("focus_right", Context::Global, "Go back to the chat"),
    Action::FocusDir(Dir::Up) => ("focus_up", Context::Global, "Go to the messages"),
    Action::FocusDir(Dir::Down) => ("focus_down", Context::Global, "Go to the composer"),
    Action::FocusRoomFilter => ("focus_room_filter", Context::Global, "Find a room"),
    Action::ToggleHelp => ("help", Context::Global, "This help"),
    Action::CycleTheme => ("cycle_theme", Context::Global, "Next theme"),
    Action::ToggleSidebar => ("toggle_sidebar", Context::Global, "Hide or show the room list"),
    Action::Back => ("back", Context::Global, "Close, cancel or go back"),
    Action::PageUp => ("page_up", Context::Global, "Scroll messages up"),
    Action::PageDown => ("page_down", Context::Global, "Scroll messages down"),
    Action::OpenEmoji => ("emoji", Context::Global, "Emoji picker"),
    Action::Attach => ("attach", Context::Global, "Attach a file"),
    Action::RecordVoice => ("record_voice", Context::Global, "Record a voice message"),
    Action::Search => ("search", Context::Global, "Find in this room"),
    Action::SearchEverywhere => ("search_all", Context::Global, "Search all rooms"),
    Action::SpaceNext => ("space_next", Context::Global, "Next space (then all rooms)"),
    Action::SpacePrev => ("space_prev", Context::Global, "Previous space"),
    Action::SpaceInfo => ("space_info", Context::Global, "Space info and its rooms"),
    Action::FilterUnread => ("filter_unread", Context::Global, "Filter: Unread only"),
    Action::FilterPeople => ("filter_people", Context::Global, "Filter: People only"),
    Action::RoomPrev => ("room_prev", Context::Global, "Previous room"),
    Action::RoomNext => ("room_next", Context::Global, "Next room"),
    Action::RoomActive => ("room_active", Context::Global, "Newest room with notifications"),
    Action::LastRoom => ("last_room", Context::Global, "Last visited room"),
    Action::JumpToDate => ("jump_to_date", Context::Global, "Jump to date"),
    Action::SendNotice => ("send_notice", Context::Global, "Send a notice"),
    Action::OpenSettings => ("settings", Context::Global, "Settings"),
    Action::OpenPalette => ("palette", Context::Global, "Command palette"),
    Action::NewRoom => ("new_room", Context::Global, "New chat or room…"),
    Action::RoomInfo => ("room_info", Context::Global, "Room info and members"),
    Action::LeaveRoom => ("leave_room", Context::Global, "Leave this room"),
    Action::InviteUser => ("invite_user", Context::Global, "Invite someone to this room"),
    Action::AcceptInvite => ("accept_invite", Context::Global, "Accept invitation"),
    Action::DeclineInvite => ("decline_invite", Context::Global, "Decline invitation"),
    Action::WithdrawKnock => ("withdraw_knock", Context::Global, "Withdraw join request"),
    Action::StartVerification => ("start_verification", Context::Global, "Encryption / Verify device"),
    Action::CloseThread => ("close_thread", Context::Global, "Close thread"),
    Action::ContextMenu => ("context_menu", Context::Global, "Menu for what has the focus"),
    Action::JumpToUnread => ("jump_to_unread", Context::Global, "Jump to first unread"),
    Action::ToggleUnread => ("toggle_unread", Context::Global, "Mark room as read or unread"),
    Action::MarkAllRead => ("mark_all_read", Context::Global, "Mark all rooms as read"),
    Action::CloseChat => ("close_chat", Context::Global, "Close the chat and show the room list"),
    Action::Doctor => ("doctor", Context::Global, "What the app found here"),
    Action::ArchiveRoom => ("archive_room", Context::Global, "Archive this room as Markdown…"),
    Action::CatchUp => ("catch_up", Context::Global, "Catch up: summarise what is unread"),
    Action::DeclineCall => ("decline_call", Context::Global, "Decline call"),
    Action::IdentityChanges => ("identity_changes", Context::Global, "People whose identity changed"),
    Action::AcceptIdentity => ("accept_identity", Context::Global, "Accept a changed identity"),
    Action::WithdrawVerification => ("withdraw_verification", Context::Global, "Withdraw a verification"),
    Action::SidebarUp => ("sidebar_up", Context::Sidebar, "Previous room"),
    Action::SidebarDown => ("sidebar_down", Context::Sidebar, "Next room"),
    Action::SidebarTop => ("sidebar_top", Context::Sidebar, "First room"),
    Action::SidebarBottom => ("sidebar_bottom", Context::Sidebar, "Last room"),
    Action::SidebarOpen => ("sidebar_open", Context::Sidebar, "Open room and start typing"),
    Action::SelectOlder => ("select_older", Context::Timeline, "Select older message"),
    Action::SelectNewer => ("select_newer", Context::Timeline, "Newer message, then composer"),
    Action::Reply => ("reply", Context::Timeline, "Reply to selected message"),
    Action::Edit => ("edit", Context::Timeline, "Edit (own messages)"),
    Action::React => ("react", Context::Timeline, "React with an emoji"),
    Action::Delete => ("delete", Context::Timeline, "Delete message"),
    Action::DeleteWithReason => ("delete_with_reason", Context::Timeline, "Delete with a reason…"),
    Action::Copy => ("copy", Context::Timeline, "Copy text"),
    Action::CopyCode => ("copy_code", Context::Timeline, "Copy code block"),
    Action::Save => ("save", Context::Timeline, "Save file or picture"),
    Action::Open => ("open", Context::Timeline, "Open link, picture or file"),
    Action::OpenExternal => ("open_external", Context::Timeline, "Open in system viewer"),
    Action::OpenCall => ("open_call", Context::Timeline, "Open call in browser"),
    Action::GoToNewRoom => ("go_to_new_room", Context::Timeline, "Go to the new room of a replaced room"),
    Action::GoToOldRoom => ("go_to_old_room", Context::Timeline, "Go to the old room this one replaced"),
    Action::OpenThread => ("open_thread", Context::Timeline, "Open the message's thread"),
    Action::JumpToReply => ("jump_to_reply", Context::Timeline, "Go to replied message"),
    Action::PinMessage => ("pin_message", Context::Timeline, "Pin or unpin message"),
    Action::ForwardMessage => ("forward_message", Context::Timeline, "Forward message"),
    Action::UserInfo => ("user_info", Context::Timeline, "User info"),
    Action::MessageDetails => ("message_details", Context::Timeline, "Message details"),
    Action::SaveForLater => ("save_for_later", Context::Timeline, "Save message for later, or unsave"),
    Action::RemindMe => ("remind_me", Context::Timeline, "Remind me of this message…"),
    Action::OpenSaved => ("saved_messages", Context::Timeline, "Saved messages and reminders"),
    Action::CreatePoll => ("create_poll", Context::Global, "Start a poll…"),
    Action::OpenStickers => ("stickers", Context::Global, "Send a sticker…"),
    Action::OpenPinned => ("open_pinned", Context::Timeline, "Pinned messages"),
    Action::OpenThreads => ("threads", Context::Timeline, "Threads of this room"),
    Action::OpenGallery => ("gallery", Context::Global, "Media and files of this room"),
    Action::RetryDecryption => ("retry_decryption", Context::Timeline, "Try decrypting again"),
    Action::JumpToNewest => ("jump_to_newest", Context::Timeline, "Jump to newest"),
    Action::JumpToOldest => ("jump_to_oldest", Context::Timeline, "Jump to oldest"),
    Action::PlayAudio => ("play_audio", Context::Timeline, "Play or stop voice and audio"),
    Action::PauseAudio => ("pause_audio", Context::Timeline, "Pause or resume audio (mpv)"),
    Action::SeekAudio(Dir::Left) => ("audio_back", Context::Timeline, "Audio back 5 s (mpv)"),
    Action::SeekAudio(Dir::Right) => ("audio_forward", Context::Timeline, "Audio forward 5 s (mpv)"),
    Action::PlaybackSpeed => ("audio_speed", Context::Timeline, "Audio playback speed"),
    Action::Transcribe => ("transcribe", Context::Timeline, "Transcribe voice or audio"),
    Action::TranscribeAgain => ("transcribe_again", Context::Timeline, "Transcribe again"),
    Action::TranslateAgain => ("translate_again", Context::Timeline, "Translate again"),
    Action::Translate => ("translate", Context::Timeline, "Translate message"),
    Action::Send => ("send", Context::Composer, "Send"),
    Action::Newline => ("newline", Context::Composer, "Line break"),
    Action::CancelCompose => ("cancel_compose", Context::Composer, "Cancel reply or edit"),
    Action::ComposeInEditor => ("compose_in_editor", Context::Composer, "Write in $EDITOR"),
    Action::PastePicture => ("paste_picture", Context::Composer, "Paste picture from clipboard"),
    Action::PlayVoiceNote => ("play_voice_note", Context::Composer, "Listen to waiting voice message"),
    Action::EditLast => ("edit_last", Context::Composer, "Edit your last message"),
}

pub fn action_by_name(name: &str) -> Option<ActionSpec> {
    let key = name.trim().to_ascii_lowercase();
    ACTIONS.iter().copied().find(|spec| spec.name == key)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub context: Context,
    pub code: KeyCode,
    pub mods: KeyModifiers,
    pub action: Action,
    pub label: Cow<'static, str>,
    pub description: &'static str,
}

/// The editor shows only actions that can be bound; this is the answer for another.
const NOT_BINDABLE: &str = "This action cannot have a key";

/// Effective keymap built from a preset plus any valid user overrides.
type ResolvedRawEntry = (String, Context, ActionSpec, Vec<(KeyCode, KeyModifiers)>);

struct ConflictLog<'a> {
    source: &'a str,
    warnings: &'a mut Vec<String>,
    deferred: &'a [(Context, Action)],
}

#[derive(Debug, Clone)]
pub struct Keymap {
    preset: Preset,
    bindings: Vec<Binding>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::from_preset(Preset::Default)
    }
}

impl Keymap {
    pub fn preset_bindings(preset: Preset) -> Vec<Binding> {
        let mut bindings = DEFAULT.to_vec();
        if preset == Preset::Vim {
            for extra in VIM_EXTRA {
                // Remove any duplicate in the same (context, code, mods) slot before appending.
                bindings.retain(|b| {
                    !(b.context == extra.context && b.code == extra.code && b.mods == extra.mods)
                });
                bindings.push(extra.clone());
            }
        }
        bindings
    }

    pub fn from_preset(preset: Preset) -> Self {
        Self {
            preset,
            bindings: Self::preset_bindings(preset),
        }
    }

    /// Loads `preset` and `[keys]` from `Config`. Never fails: invalid entries record warnings and
    /// leave `Action::Quit` reachable.
    pub fn from_config(config: &Config) -> (Self, Vec<String>) {
        Self::from_raw(&config.raw_key_config())
    }

    pub fn from_raw(raw: &RawKeyConfig) -> (Self, Vec<String>) {
        let mut warnings = raw.syntax_warnings.clone();
        let chosen_preset = match (&raw.keys_preset, &raw.top_preset) {
            (Some(res), _) => Some(res),
            (None, Some(res)) => Some(res),
            (None, None) => None,
        };
        let preset = match chosen_preset {
            Some(Ok(name)) => match Preset::from_name(name) {
                Some(p) => p,
                None => {
                    warnings.push(format!(
                        "unknown key preset \"{name}\" (expected \"default\" or \"vim\")"
                    ));
                    Preset::Default
                }
            },
            Some(Err(err)) => {
                warnings.push(err.clone());
                Preset::Default
            }
            None => Preset::Default,
        };

        let mut map = Self::from_preset(preset);
        let mut resolved: Vec<ResolvedRawEntry> = Vec::new();

        for (action_name, val) in &raw.root_entries {
            if let Some(entry) =
                Self::parse_raw_entry("[keys]", None, action_name, val, &mut warnings)
            {
                resolved.push(entry);
            }
        }
        for (section_name, entries) in &raw.sections {
            let Some(ctx) = Context::from_config_name(section_name) else {
                warnings.push(format!(
                    "unknown key context \"[keys.{section_name}]\" (expected global, sidebar, timeline, composer)"
                ));
                continue;
            };
            let source = format!("[keys.{section_name}]");
            for (action_name, val) in entries {
                if let Some(entry) =
                    Self::parse_raw_entry(&source, Some(ctx), action_name, val, &mut warnings)
                {
                    resolved.push(entry);
                }
            }
        }

        // Actions explicitly set later in the same config will clear/replace their own preset keys,
        // so moving an action's old key to another action in the same file stays warning-free.
        let remaining_actions: Vec<(Context, Action)> = resolved
            .iter()
            .map(|(_, ctx, spec, _)| (*ctx, spec.action))
            .collect();
        for (idx, (source, ctx, spec, keys)) in resolved.iter().enumerate() {
            map.replace_action_bindings(
                *ctx,
                *spec,
                keys,
                Some(ConflictLog {
                    source: source.as_str(),
                    warnings: &mut warnings,
                    deferred: &remaining_actions[idx + 1..],
                }),
            );
        }

        if !map.bindings.iter().any(|b| b.action == Action::Quit) {
            map.enforce_quit_rail(&mut warnings);
        }
        (map, warnings)
    }

    fn parse_raw_entry(
        source: &str,
        explicit_ctx: Option<Context>,
        action_name: &str,
        value: &RawKeyValue,
        warnings: &mut Vec<String>,
    ) -> Option<ResolvedRawEntry> {
        let Some(spec) = action_by_name(action_name) else {
            warnings.push(format!(
                "{source}.{action_name}: unknown action \"{action_name}\""
            ));
            return None;
        };
        let ctx = explicit_ctx.unwrap_or(spec.default_context);
        let keys = match value {
            RawKeyValue::Invalid(err) => {
                warnings.push(format!("{source}.{action_name}: {err}"));
                return None;
            }
            RawKeyValue::Str(s) if s.trim().eq_ignore_ascii_case("none") => Some(Vec::new()),
            RawKeyValue::Str(s) => match parse_key(ctx, s) {
                Ok(key) => Some(vec![key]),
                Err(err) => {
                    warnings.push(format!("{source}.{action_name}: {err}"));
                    None
                }
            },
            RawKeyValue::List(items) if items.is_empty() => Some(Vec::new()),
            RawKeyValue::List(items) => {
                let mut valid = Vec::new();
                for item in items {
                    match item {
                        Ok(s) => match parse_key(ctx, s) {
                            Ok(key) => {
                                if !valid.contains(&key) {
                                    valid.push(key);
                                }
                            }
                            Err(err) => warnings.push(format!("{source}.{action_name}: {err}")),
                        },
                        Err(err) => warnings.push(format!("{source}.{action_name}: {err}")),
                    }
                }
                (!valid.is_empty()).then_some(valid)
            }
        }?;
        Some((source.to_owned(), ctx, spec, keys))
    }

    fn replace_action_bindings(
        &mut self,
        ctx: Context,
        spec: ActionSpec,
        keys: &[(KeyCode, KeyModifiers)],
        mut conflict_log: Option<ConflictLog<'_>>,
    ) {
        let mut preserved_desc: Option<&'static str> = None;
        let mut insert_at: Option<usize> = None;
        let mut i = 0;
        while i < self.bindings.len() {
            if self.bindings[i].context == ctx && self.bindings[i].action == spec.action {
                insert_at.get_or_insert(i);
                preserved_desc.get_or_insert(self.bindings[i].description);
                self.bindings.remove(i);
            } else {
                i += 1;
            }
        }
        let desc = preserved_desc.unwrap_or(spec.description);

        // Dedup conflicts in reverse or forward order: last one wins cleanly.
        let mut to_insert = Vec::with_capacity(keys.len());
        for &(code, mods) in keys {
            let mut j = 0;
            while j < self.bindings.len() {
                if self.bindings[j].context == ctx
                    && self.bindings[j].code == code
                    && self.bindings[j].mods == mods
                {
                    let prev = self.bindings.remove(j);
                    if let Some(ref mut log) = conflict_log
                        && !log.deferred.contains(&(prev.context, prev.action))
                    {
                        let prev_name = action_spec(prev.action).map_or("?", |s| s.name);
                        log.warnings.push(format!(
                            "{}.{}: '{}' overrides '{}' in {}",
                            log.source,
                            spec.name,
                            format_label(code, mods),
                            prev_name,
                            ctx.title()
                        ));
                    }
                    if let Some(pos) = insert_at
                        && j < pos
                    {
                        insert_at = Some(pos - 1);
                    }
                } else {
                    j += 1;
                }
            }
            to_insert.push(Binding {
                context: ctx,
                code,
                mods,
                action: spec.action,
                label: Cow::Owned(format_label(code, mods)),
                description: desc,
            });
        }

        let at = insert_at
            .unwrap_or_else(|| self.insert_position_for(ctx))
            .min(self.bindings.len());
        self.bindings.splice(at..at, to_insert);
    }

    fn insert_position_for(&self, ctx: Context) -> usize {
        if let Some(last) = self.bindings.iter().rposition(|b| b.context == ctx) {
            return last + 1;
        }
        let rank = Context::ALL.iter().position(|c| *c == ctx).unwrap_or(3);
        self.bindings
            .iter()
            .position(|b| {
                Context::ALL
                    .iter()
                    .position(|c| *c == b.context)
                    .unwrap_or(3)
                    > rank
            })
            .unwrap_or(self.bindings.len())
    }

    fn enforce_quit_rail(&mut self, warnings: &mut Vec<String>) {
        let code = Char('q');
        let mods = CTRL;
        self.bindings
            .retain(|b| !(b.context == Context::Global && b.code == code && b.mods == mods));
        let at = self.insert_position_for(Context::Global);
        self.bindings.insert(
            at,
            bind(Context::Global, code, mods, Action::Quit, "Ctrl-Q", "Quit"),
        );
        warnings.push("Quit cannot be unbound; restored Ctrl-Q in Everywhere".to_owned());
    }

    pub fn preset(&self) -> Preset {
        self.preset
    }

    pub fn bindings(&self) -> &[Binding] {
        &self.bindings
    }

    /// True if any binding differs from `self.preset`'s clean defaults.
    pub fn has_overrides(&self) -> bool {
        let base = Self::preset_bindings(self.preset);
        for ctx in Context::ALL {
            for spec in ACTIONS {
                let cur: Vec<_> = self
                    .bindings
                    .iter()
                    .filter(|b| b.context == ctx && b.action == spec.action)
                    .map(|b| (b.code, b.mods))
                    .collect();
                let def: Vec<_> = base
                    .iter()
                    .filter(|b| b.context == ctx && b.action == spec.action)
                    .map(|b| (b.code, b.mods))
                    .collect();
                if cur != def {
                    return true;
                }
            }
        }
        false
    }

    /// Short description shown in Settings and Command Palette (e.g. `"default"`, `"vim"`, `"vim (edited)"`).
    pub fn preset_summary(&self) -> String {
        if self.has_overrides() {
            format!("{} (edited)", self.preset.name())
        } else {
            self.preset.name().to_owned()
        }
    }

    /// The action bound to `key` in `context`, falling back to global bindings.
    /// Plain printable characters in `Composer` never resolve to an action so typing always works.
    pub fn lookup(&self, context: Context, key: KeyEvent) -> Option<Action> {
        let (code, mods) = normalize(key);
        if context == Context::Composer && mods.is_empty() && matches!(code, Char(_)) {
            return None;
        }
        self.lookup_in(context, code, mods)
            .or_else(|| self.lookup_in(Context::Global, code, mods))
    }

    fn lookup_in(&self, context: Context, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        self.bindings
            .iter()
            .find(|b| b.context == context && b.code == code && b.mods == mods)
            .map(|b| b.action)
    }

    /// Whether what `key` does in `context` is the user's own choice: the binding that decides
    /// it is not one of the preset's. The preset's own action counts too where the user gave it
    /// the key in one pane only (`[keys.composer]`).
    pub fn is_own(&self, context: Context, key: KeyEvent) -> bool {
        let (code, mods) = normalize(key);
        let Some(action) = self.lookup(context, key) else {
            return false;
        };
        let here = self.lookup_in(context, code, mods).is_some();
        let context = if here { context } else { Context::Global };
        !Self::preset_bindings(self.preset)
            .iter()
            .any(|b| (b.context, b.code, b.mods, b.action) == (context, code, mods, action))
    }

    /// Matches global `Quit` or `Suspend` shortcuts behind popups/viewer without intercepting
    /// plain characters that belong in popup text inputs.
    pub fn lookup_popup_global(&self, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        if !(mods.intersects(CTRL | ALT) || matches!(code, KeyCode::F(_))) {
            return None;
        }
        self.lookup_in(Context::Global, code, mods)
            .filter(|a| matches!(a, Action::Quit | Action::Suspend))
    }

    /// The global shortcut that takes the find bar's place (see `App::leave_find_bar`).
    /// Plain characters are what is looked for.
    pub fn lookup_from_find_bar(&self, code: KeyCode, mods: KeyModifiers) -> Option<Action> {
        if !(mods.intersects(CTRL | ALT) || matches!(code, KeyCode::F(_))) {
            return None;
        }
        self.lookup_in(Context::Global, code, mods)
            .filter(|a| a.replaces_find_bar())
    }

    /// First key label for `(context, action)` without falling back to other contexts.
    pub fn label_in(&self, context: Context, action: Action) -> Option<&str> {
        self.bindings
            .iter()
            .find(|b| b.context == context && b.action == action)
            .map(|b| b.label.as_ref())
    }

    /// The keys that perform `action` while `context` has the focus, in the order
    /// they are listed: those bound everywhere, unless the context uses the key for
    /// something else, then those bound in the context itself.
    pub fn labels_from(&self, context: Context, action: Action) -> Vec<&str> {
        let everywhere = self
            .bindings
            .iter()
            .filter(|b| b.context == Context::Global && context != Context::Global)
            .filter(|b| {
                self.lookup_in(context, b.code, b.mods)
                    .is_none_or(|taken| taken == action)
            });
        let there = self.bindings.iter().filter(|b| b.context == context);
        everywhere
            .chain(there)
            .filter(|b| b.action == action)
            .map(|b| b.label.as_ref())
            .collect()
    }

    /// The key that gives up a reply or an edit from the composer, to name it there:
    /// the one bound to `CancelCompose`; else the `Back` key, unless the composer has
    /// another use for it (the vim preset's Esc goes to the messages); else Ctrl-C,
    /// which is not a binding and always does.
    pub fn cancel_compose_label(&self) -> &str {
        let composer = |action| {
            self.bindings
                .iter()
                .filter(|b| matches!(b.context, Context::Composer | Context::Global))
                .filter(|b| b.action == action)
                // A global key counts only where the composer does not take it.
                .find(|b| {
                    self.lookup_in(Context::Composer, b.code, b.mods)
                        .is_none_or(|a| a == action)
                })
                .map(|b| b.label.as_ref())
        };
        composer(Action::CancelCompose)
            .or_else(|| composer(Action::Back))
            .unwrap_or("Ctrl-C")
    }

    /// Last key label for `(context, action)` (useful where `DEFAULT` lists a secondary key first,
    /// e.g. `Open` has `v` before `o` in `Timeline`).
    pub fn last_label_in(&self, context: Context, action: Action) -> Option<&str> {
        self.bindings
            .iter()
            .rfind(|b| b.context == context && b.action == action)
            .map(|b| b.label.as_ref())
    }

    /// Primary label for `action`, preferring `Global` then any context.
    pub fn label_for(&self, action: Action) -> Option<&str> {
        self.label_in(Context::Global, action).or_else(|| {
            self.bindings
                .iter()
                .find(|b| b.action == action)
                .map(|b| b.label.as_ref())
        })
    }

    /// Key label for returning from a detached view to the live timeline, if bound.
    pub fn jump_to_newest_label(&self) -> Option<&str> {
        self.label_in(Context::Timeline, Action::JumpToNewest)
            .or_else(|| self.label_in(Context::Global, Action::JumpToNewest))
    }

    /// All labels for `(context, action)` in declaration order.
    pub fn labels_in(&self, context: Context, action: Action) -> Vec<&str> {
        self.bindings
            .iter()
            .filter(|b| b.context == context && b.action == action)
            .map(|b| b.label.as_ref())
            .collect()
    }

    /// All keys bound to `(context, action)` formatted for config persistence, or `None` when the
    /// current keys equal the active preset's default for `(context, action)`.
    pub fn config_override_for(&self, context: Context, action: Action) -> Option<Vec<String>> {
        let current: Vec<_> = self
            .bindings
            .iter()
            .filter(|b| b.context == context && b.action == action)
            .map(|b| (b.code, b.mods))
            .collect();
        let base: Vec<_> = Self::preset_bindings(self.preset)
            .into_iter()
            .filter(|b| b.context == context && b.action == action)
            .map(|b| (b.code, b.mods))
            .collect();
        if current == base {
            None
        } else {
            Some(
                current
                    .into_iter()
                    .map(|(code, mods)| format_config_key(code, mods))
                    .collect(),
            )
        }
    }

    /// Checks whether binding `(code, mods)` to `target` in `context` would displace another
    /// action, and whether doing so is blocked by the `Quit` safety rail.
    pub fn check_rebind(
        &self,
        context: Context,
        target: Action,
        code: KeyCode,
        mods: KeyModifiers,
    ) -> Result<Option<Action>, String> {
        let displaced = self
            .bindings
            .iter()
            .find(|b| {
                b.context == context && b.code == code && b.mods == mods && b.action != target
            })
            .map(|b| b.action);
        if displaced == Some(Action::Quit)
            && self.quit_count_excluding(context, Action::Quit, Some((code, mods))) == 0
        {
            return Err(format!(
                "{} is the only binding for Quit — bind another key to Quit first",
                format_label(code, mods)
            ));
        }
        Ok(displaced)
    }

    fn quit_count_excluding(
        &self,
        context: Context,
        action: Action,
        only_key: Option<(KeyCode, KeyModifiers)>,
    ) -> usize {
        self.bindings
            .iter()
            .filter(|b| {
                if b.action != Action::Quit {
                    return false;
                }
                if b.context != context {
                    return true;
                }
                match only_key {
                    Some((c, m)) => !(b.code == c && b.mods == m),
                    None => action != Action::Quit,
                }
            })
            .count()
    }

    /// Binds `(context, target)` to the single key `(code, mods)`, removing any displaced binding
    /// in `context`. Returns the displaced `Action` (if any) so persistence can update both.
    pub fn apply_rebind(
        &mut self,
        context: Context,
        target: Action,
        code: KeyCode,
        mods: KeyModifiers,
    ) -> Option<Action> {
        let displaced = self
            .bindings
            .iter()
            .find(|b| {
                b.context == context && b.code == code && b.mods == mods && b.action != target
            })
            .map(|b| b.action);
        // Only actions that can be bound appear in the editor; another one changes nothing.
        let spec = action_spec(target)?;
        self.replace_action_bindings(context, spec, &[(code, mods)], None);
        displaced
    }

    /// Removes all bindings for `(context, action)`, refusing if that removes the last `Quit`.
    pub fn unbind_action(&mut self, context: Context, action: Action) -> Result<(), String> {
        if action == Action::Quit && self.quit_count_excluding(context, action, None) == 0 {
            return Err("Quit must keep at least one key binding".to_owned());
        }
        let spec = action_spec(action).ok_or_else(|| NOT_BINDABLE.to_owned())?;
        self.replace_action_bindings(context, spec, &[], None);
        Ok(())
    }

    /// Resets `(context, action)` back to `self.preset`'s default, reclaiming displaced keys in
    /// `context` unless that would remove the last `Quit`. Returns every action whose config entry
    /// should be re-evaluated (`target` plus any displaced actions).
    pub fn reset_action(
        &mut self,
        context: Context,
        action: Action,
    ) -> Result<Vec<Action>, String> {
        let base_keys: Vec<_> = Self::preset_bindings(self.preset)
            .into_iter()
            .filter(|b| b.context == context && b.action == action)
            .map(|b| (b.code, b.mods))
            .collect();
        let mut displaced = Vec::new();
        for &(code, mods) in &base_keys {
            if let Some(other) = self.check_rebind(context, action, code, mods)?
                && !displaced.contains(&other)
            {
                displaced.push(other);
            }
        }
        let spec = action_spec(action).ok_or_else(|| NOT_BINDABLE.to_owned())?;
        self.replace_action_bindings(context, spec, &base_keys, None);
        let mut touched = vec![action];
        touched.extend(displaced);
        Ok(touched)
    }

    /// Switches preset while keeping any non-default overrides that still differ from the previous preset.
    pub fn switch_preset(&mut self, next: Preset) -> Vec<String> {
        type PreservedOverride = (Context, ActionSpec, Vec<(KeyCode, KeyModifiers)>);
        let mut preserved: Vec<PreservedOverride> = Vec::new();
        for ctx in Context::ALL {
            for spec in ACTIONS {
                let current: Vec<_> = self
                    .bindings
                    .iter()
                    .filter(|b| b.context == ctx && b.action == spec.action)
                    .map(|b| (b.code, b.mods))
                    .collect();
                let old_base: Vec<_> = Self::preset_bindings(self.preset)
                    .into_iter()
                    .filter(|b| b.context == ctx && b.action == spec.action)
                    .map(|b| (b.code, b.mods))
                    .collect();
                if current != old_base {
                    preserved.push((ctx, *spec, current));
                }
            }
        }
        *self = Self::from_preset(next);
        let mut warnings = Vec::new();
        let remaining_actions: Vec<(Context, Action)> = preserved
            .iter()
            .map(|(ctx, spec, _)| (*ctx, spec.action))
            .collect();
        for (idx, (ctx, spec, keys)) in preserved.iter().enumerate() {
            self.replace_action_bindings(
                *ctx,
                *spec,
                keys,
                Some(ConflictLog {
                    source: "custom",
                    warnings: &mut warnings,
                    deferred: &remaining_actions[idx + 1..],
                }),
            );
        }
        if !self.bindings.iter().any(|b| b.action == Action::Quit) {
            self.enforce_quit_rail(&mut warnings);
        }
        warnings
    }
}

#[cfg(test)]
mod tests;
