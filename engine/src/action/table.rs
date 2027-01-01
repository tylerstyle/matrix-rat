//! The table of actions: what is true of each one, whatever the app is doing at the moment.
//!
//! A row is an action. Its columns, from left to right:
//!
//! 1. its **name** in the config, under `[keys]`. Configs hold it, so it never changes;
//! 2. **where** its keys hold ([`Context`]), unless the config names another place;
//! 3. what it is **about** ([`About`]): the open chat, its selected message, or neither;
//! 4. what its key does while it is **held** down ([`Held`]);
//! 5. how it gets into the command **palette** ([`InPalette`]);
//! 6. what it is **called** in the help, the key-bindings editor and the palette;
//! 7. the **words** it is found by in the palette besides that.
//!
//! What no key can be bound to stands below the others, with the columns 3, 4, 5 and 7 only.
//!
//! # A new action
//!
//! 1. Its variant in [`Action`], and its row here. If it gets a default key: a `bind` in
//!    `keymap/defaults.rs`.
//! 2. What it does: an arm in `App::carry_out`.
//! 3. When it can be done, and what is said when it cannot: an arm in `why_not` in
//!    `palette/actions.rs`. If the palette calls it by another name than column 6, or by one that
//!    changes: an arm in `title`, there too.
//!
//! The compiler asks for these three. Tests ask whether column 3 agrees with what the action does
//! (`app/needs.rs`), whether the palette lists it as column 5 says, and for a way to it on a phone
//! (`every_action_has_a_way_without_esc_ctrl_or_alt`). Others ask whether column 4 is right
//! (`app/once/steps.rs`), whether the words of column 7 find it (`palette/tests.rs`), for its line in
//! `docs/KEYS.md` (`pages.rs`), and for two decisions (`app/decided.rs`): which of the two apps can
//! do it (`platform.rs`), and whether it belongs into the menu of a message, a room or the composer
//! (`menu/entries.rs`).
//!
//! Nobody asks for `keeps_viewer` in `app/palette.rs`, if a picture or a video that is open is to
//! stay open when the action is chosen in the palette above it.

use super::{Action, Dir, Pane};
use crate::keymap::Context;

/// What an action is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum About {
    /// The app, the room list, the room under its cursor, another room: there need not be an
    /// open chat.
    App,
    /// The open chat: its messages, its composer, or the room as the one that is open. Without
    /// one the action is not performed, and the palette greys it ([`Action::needs_open_chat`]).
    Chat,
    /// The selected message, so the open chat too. The palette does it to the message that was
    /// selected when it opened, or not at all.
    Message,
}

/// What a key does while it is held down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// Once for each press, however long that is.
    Once,
    /// Again and again: every time is one step farther, through what may be long, or one more
    /// line of what is written.
    Repeats,
}

/// How an action gets into the command palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InPalette {
    /// It is listed, with its key if it has one.
    Listed,
    /// The files of `palette` make its entry one by one: it is there only at times, is named after
    /// a room or a person, or has a place of its own in the list.
    Own,
    /// It is not listed: a step to the next message, say, makes no sense from there.
    Never,
}

/// What the table says of an action besides its name.
#[derive(Debug, PartialEq, Eq)]
pub struct Facts {
    pub about: About,
    pub held: Held,
    pub palette: InPalette,
    pub words: &'static [&'static str],
}

/// An action that a key can be bound to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionSpec {
    pub action: Action,
    pub name: &'static str,
    pub default_context: Context,
    pub description: &'static str,
}

macro_rules! action_table {
    (
        for_keys {
            $( Action::$variant:ident $( ( $arg:path ) )? => (
                $name:literal, $context:ident, $about:ident, $held:ident, $palette:ident,
                $description:literal, [ $( $word:literal ),* ]
            ) ),* $(,)?
        }
        without_keys {
            $( $other:pat => (
                $other_about:ident, $other_held:ident, $other_palette:ident,
                [ $( $other_word:literal ),* ]
            ) ),* $(,)?
        }
    ) => {
        /// Every action that a key can be bound to, in the order of the help and the key-bindings
        /// editor.
        pub const ACTIONS: &[ActionSpec] = &[
            $(
                ActionSpec {
                    action: Action::$variant $( ( $arg ) )?,
                    name: $name,
                    default_context: Context::$context,
                    description: $description,
                },
            )*
        ];

        /// The action's name and what it is called; `None` if no key can be bound to it.
        pub fn action_spec(action: Action) -> Option<ActionSpec> {
            match action {
                $(
                    Action::$variant $( ( $arg ) )? => Some(ActionSpec {
                        action: Action::$variant $( ( $arg ) )?,
                        name: $name,
                        default_context: Context::$context,
                        description: $description,
                    }),
                )*
                $( $other => None, )*
            }
        }

        impl Action {
            /// What the table says of the action.
            pub fn facts(self) -> &'static Facts {
                match self {
                    $(
                        Action::$variant $( ( $arg ) )? => &Facts {
                            about: About::$about,
                            held: Held::$held,
                            palette: InPalette::$palette,
                            words: &[ $( $word ),* ],
                        },
                    )*
                    $(
                        $other => &Facts {
                            about: About::$other_about,
                            held: Held::$other_held,
                            palette: InPalette::$other_palette,
                            words: &[ $( $other_word ),* ],
                        },
                    )*
                }
            }
        }
    };
}

action_table! {
    for_keys {
        // Action                         name                     where     about    held     palette  called, and found by
        Action::Quit                    => ("quit",                  Global,   App,     Once,    Listed,  "Quit", []),
        Action::Suspend                 => ("suspend",               Global,   App,     Once,    Listed,  "Suspend to the shell", []),
        Action::FocusNext               => ("focus_next",            Global,   Chat,    Once,    Never,   "Next pane", []),
        Action::FocusPrev               => ("focus_prev",            Global,   Chat,    Once,    Never,   "Previous pane", []),
        Action::Focus(Pane::Sidebar)    => ("focus_sidebar",         Global,   App,     Once,    Listed,  "Room list", []),
        Action::Focus(Pane::Timeline)   => ("focus_timeline",        Global,   Chat,    Once,    Listed,  "Messages", []),
        Action::Focus(Pane::Composer)   => ("focus_composer",        Global,   Chat,    Once,    Listed,  "Composer", []),
        Action::FocusDir(Dir::Left)     => ("focus_left",            Global,   App,     Once,    Never,   "Go to the room list", []),
        Action::FocusDir(Dir::Right)    => ("focus_right",           Global,   Chat,    Once,    Never,   "Go back to the chat", []),
        Action::FocusDir(Dir::Up)       => ("focus_up",              Global,   Chat,    Once,    Never,   "Go to the messages", []),
        Action::FocusDir(Dir::Down)     => ("focus_down",            Global,   Chat,    Once,    Never,   "Go to the composer", []),
        Action::FocusRoomFilter         => ("focus_room_filter",     Global,   App,     Once,    Listed,  "Find a room",
            ["filter rooms", "alt-r"]),
        Action::ToggleHelp              => ("help",                  Global,   App,     Once,    Listed,  "This help",
            ["key bindings", "shortcuts", "help"]),
        Action::CycleTheme              => ("cycle_theme",           Global,   App,     Once,    Listed,  "Next theme", []),
        Action::ToggleSidebar           => ("toggle_sidebar",        Global,   App,     Once,    Listed,  "Hide or show the room list", []),
        Action::Back                    => ("back",                  Global,   App,     Once,    Never,   "Close, cancel or go back", []),
        Action::PageUp                  => ("page_up",               Global,   Chat,    Repeats, Never,   "Scroll messages up", []),
        Action::PageDown                => ("page_down",             Global,   Chat,    Repeats, Never,   "Scroll messages down", []),
        Action::OpenEmoji               => ("emoji",                 Global,   Chat,    Once,    Listed,  "Emoji picker", []),
        Action::Attach                  => ("attach",                Global,   Chat,    Once,    Listed,  "Attach a file",
            ["upload", "send file", "attach"]),
        Action::RecordVoice             => ("record_voice",          Global,   Chat,    Once,    Listed,  "Record a voice message",
            ["voice note", "microphone", "audio message", "record", "stop recording"]),
        Action::Search                  => ("search",                Global,   Chat,    Once,    Listed,  "Find in this room", []),
        Action::SearchEverywhere        => ("search_all",            Global,   App,     Once,    Listed,  "Search all rooms",
            ["search messages", "global search", "find across rooms"]),
        Action::SpaceNext               => ("space_next",            Global,   App,     Repeats, Listed,  "Next space (then all rooms)", []),
        Action::SpacePrev               => ("space_prev",            Global,   App,     Repeats, Listed,  "Previous space", []),
        Action::SpaceInfo               => ("space_info",            Global,   App,     Once,    Own,     "Space info and its rooms",
            ["space settings", "rooms of the space", "space members"]),
        Action::FilterUnread            => ("filter_unread",         Global,   App,     Once,    Listed,  "Filter: Unread only",
            ["unread rooms only", "unread only", "quick filter", "unread filter"]),
        Action::FilterPeople            => ("filter_people",         Global,   App,     Once,    Listed,  "Filter: People only",
            ["direct chats only", "people only", "dm filter", "quick filter"]),
        Action::RoomPrev                => ("room_prev",             Global,   App,     Repeats, Never,   "Previous room", []),
        Action::RoomNext                => ("room_next",             Global,   App,     Repeats, Never,   "Next room", []),
        Action::RoomActive              => ("room_active",           Global,   App,     Once,    Listed,  "Newest room with notifications",
            ["next unread room", "active room", "go to notification"]),
        Action::LastRoom                => ("last_room",             Global,   App,     Once,    Listed,  "Last visited room",
            ["previous room", "last room", "back", "switch back", "alternate room"]),
        Action::JumpToDate              => ("jump_to_date",          Global,   Chat,    Once,    Listed,  "Jump to date",
            ["goto", "/goto", "date", "calendar", "history", "timestamp"]),
        Action::SendNotice              => ("send_notice",           Global,   Chat,    Once,    Listed,  "Send a notice",
            ["notice", "/notice", "m.notice", "muted", "bot"]),
        Action::OpenSettings            => ("settings",              Global,   App,     Once,    Listed,  "Settings", []),
        Action::OpenPalette             => ("palette",               Global,   App,     Once,    Never,   "Command palette", []),
        Action::NewRoom                 => ("new_room",              Global,   App,     Once,    Listed,  "New chat or room…", []),
        Action::RoomInfo                => ("room_info",             Global,   App,     Once,    Listed,  "Room info and members",
            ["room settings", "guest access", "who can join", "join rule", "room directory",
             "public directory", "who can read history", "permissions", "room picture",
             "room addresses", "upgrade room"]),
        Action::LeaveRoom               => ("leave_room",            Global,   App,     Once,    Own,     "Leave this room",
            ["leave room", "leave this room", "leave chat", "part", "forget room",
             "withdraw request", "cancel request"]),
        Action::InviteUser              => ("invite_user",           Global,   App,     Once,    Own,     "Invite someone to this room",
            ["add a person", "invite user", "invite to this room"]),
        Action::AcceptInvite            => ("accept_invite",         Global,   Chat,    Once,    Own,     "Accept invitation",
            ["join room"]),
        Action::DeclineInvite           => ("decline_invite",        Global,   Chat,    Once,    Own,     "Decline invitation",
            ["reject invite", "leave room"]),
        Action::WithdrawKnock           => ("withdraw_knock",        Global,   Chat,    Once,    Own,     "Withdraw join request",
            ["cancel knock", "withdraw request", "leave room"]),
        Action::StartVerification       => ("start_verification",    Global,   App,     Once,    Own,     "Encryption / Verify device",
            ["cross-signing", "verification", "security", "setting"]),
        Action::CloseThread             => ("close_thread",          Global,   Chat,    Once,    Own,     "Close thread",
            ["back to room", "leave thread", "exit thread"]),
        Action::ContextMenu             => ("context_menu",          Global,   App,     Once,    Listed,  "Menu for what has the focus", []),
        Action::JumpToUnread            => ("jump_to_unread",        Global,   Chat,    Once,    Listed,  "Jump to first unread",
            ["new messages", "unread line", "first new message"]),
        Action::GoToNotSent             => ("go_to_not_sent",        Global,   Chat,    Once,    Listed,  "Go to what was not sent",
            ["not sent", "failed", "waiting", "stuck", "error", "try again"]),
        Action::ToggleUnread            => ("toggle_unread",         Global,   Chat,    Once,    Own,     "Mark room as read or unread",
            ["mark as read", "mark as unread", "mark read", "mark unread"]),
        Action::MarkAllRead             => ("mark_all_read",         Global,   App,     Once,    Own,     "Mark all rooms as read",
            ["mark all as read", "mark everything read", "catch up"]),
        Action::CloseChat               => ("close_chat",            Global,   Chat,    Once,    Own,     "Close the chat and show the room list",
            ["rooms", "room list", "back to the rooms", "no chat open"]),
        Action::Doctor                  => ("doctor",                Global,   App,     Once,    Own,     "What the app found here",
            ["doctor", "diagnostics", "troubleshooting", "bug report", "terminal", "does not work"]),
        Action::ArchiveRoom             => ("archive_room",          Global,   App,     Once,    Own,     "Archive this room as Markdown…",
            ["archive", "export", "save room", "markdown", "backup", "history"]),
        Action::CatchUp                 => ("catch_up",              Global,   App,     Once,    Own,     "Catch up: summarise what is unread",
            ["catch up", "summary", "summarise", "summarize", "unread", "tl;dr"]),
        // A call rings in any room, and while no chat is open.
        Action::DeclineCall             => ("decline_call",          Global,   App,     Once,    Own,     "Decline call",
            ["decline call", "reject call", "hang up", "ringing"]),
        Action::IdentityChanges         => ("identity_changes",      Global,   Chat,    Once,    Own,     "People whose identity changed",
            ["identity", "identity changed", "keys changed", "new keys", "trust", "security",
             "verification"]),
        Action::AcceptIdentity          => ("accept_identity",       Global,   Chat,    Once,    Own,     "Accept a changed identity",
            ["identity", "identity changed", "keys changed", "new keys", "trust", "security",
             "verification"]),
        Action::WithdrawVerification    => ("withdraw_verification", Global,   Chat,    Once,    Own,     "Withdraw a verification",
            ["identity", "identity changed", "keys changed", "new keys", "trust", "security",
             "verification"]),
        Action::SidebarUp               => ("sidebar_up",            Sidebar,  App,     Repeats, Never,   "Previous room", []),
        Action::SidebarDown             => ("sidebar_down",          Sidebar,  App,     Repeats, Never,   "Next room", []),
        Action::SidebarTop              => ("sidebar_top",           Sidebar,  App,     Once,    Listed,  "First room",
            ["top", "first room", "room list", "sidebar"]),
        Action::SidebarBottom           => ("sidebar_bottom",        Sidebar,  App,     Once,    Listed,  "Last room",
            ["bottom", "last room", "room list", "sidebar"]),
        Action::SidebarOpen             => ("sidebar_open",          Sidebar,  App,     Once,    Never,   "Open room and start typing", []),
        Action::SelectOlder             => ("select_older",          Timeline, Chat,    Repeats, Never,   "Select older message", []),
        Action::SelectNewer             => ("select_newer",          Timeline, Chat,    Repeats, Never,   "Newer message, then composer", []),
        Action::Reply                   => ("reply",                 Timeline, Message, Once,    Listed,  "Reply to selected message", []),
        Action::Edit                    => ("edit",                  Timeline, Message, Once,    Listed,  "Edit (own messages)", []),
        Action::React                   => ("react",                 Timeline, Message, Once,    Listed,  "React with an emoji", []),
        Action::Delete                  => ("delete",                Timeline, Message, Once,    Listed,  "Delete message",
            ["delete", "redact", "remove message"]),
        Action::DeleteWithReason        => ("delete_with_reason",    Timeline, Message, Once,    Own,     "Delete with a reason…",
            ["delete", "redact", "remove message", "reason"]),
        Action::Copy                    => ("copy",                  Timeline, Message, Once,    Listed,  "Copy text", []),
        Action::CopyCode                => ("copy_code",             Timeline, Message, Once,    Listed,  "Copy code block", []),
        Action::Save                    => ("save",                  Timeline, Message, Once,    Listed,  "Save file or picture",
            ["download original", "download", "save original"]),
        Action::Open                    => ("open",                  Timeline, Message, Once,    Listed,  "Open link, picture or file",
            ["view picture"]),
        Action::OpenExternal            => ("open_external",         Timeline, Message, Once,    Listed,  "Open in system viewer", []),
        // A call rings in any room, and while no chat is open.
        Action::OpenCall                => ("open_call",             Timeline, App,     Once,    Listed,  "Open call in browser",
            ["call", "join call", "voice", "video", "matrix.to"]),
        Action::GoToNewRoom             => ("go_to_new_room",        Timeline, Chat,    Once,    Own,     "Go to the new room of a replaced room",
            ["replaced", "upgraded", "tombstone", "continues in", "successor"]),
        Action::GoToOldRoom             => ("go_to_old_room",        Timeline, Chat,    Once,    Own,     "Go to the old room this one replaced",
            ["replaced", "upgraded", "predecessor", "previous room", "history"]),
        Action::OpenThread              => ("open_thread",           Timeline, Message, Once,    Listed,  "Open the message's thread",
            ["thread", "replies"]),
        Action::JumpToReply             => ("jump_to_reply",         Timeline, Message, Once,    Listed,  "Go to replied message",
            ["parent", "original", "reply"]),
        Action::PinMessage              => ("pin_message",           Timeline, Message, Once,    Own,     "Pin or unpin message",
            ["pin", "unpin", "pinned message"]),
        Action::ForwardMessage          => ("forward_message",       Timeline, Message, Once,    Own,     "Forward message",
            ["forward", "share message", "send to room"]),
        Action::UserInfo                => ("user_info",             Timeline, Message, Once,    Own,     "User info",
            ["profile", "sender", "member", "author", "identity"]),
        Action::MessageDetails          => ("message_details",       Timeline, Message, Once,    Own,     "Message details",
            ["details", "source", "json", "event id", "info", "read by", "when"]),
        Action::SaveForLater            => ("save_for_later",        Timeline, Message, Once,    Own,     "Save message for later, or unsave",
            ["save", "unsave", "bookmark", "later", "mark message"]),
        Action::RemindMe                => ("remind_me",             Timeline, Message, Once,    Own,     "Remind me of this message…",
            ["reminder", "remind", "later", "snooze", "alarm"]),
        // The saved messages of all rooms.
        Action::OpenSaved               => ("saved_messages",        Timeline, App,     Once,    Own,     "Saved messages and reminders",
            ["saved", "bookmarks", "reminders", "later", "marked messages"]),
        Action::CreatePoll              => ("create_poll",           Global,   Chat,    Once,    Own,     "Start a poll…",
            ["poll", "vote", "question", "survey"]),
        Action::OpenStickers            => ("stickers",              Global,   Chat,    Once,    Own,     "Send a sticker…",
            ["sticker", "image pack", "emote"]),
        Action::OpenPinned              => ("open_pinned",           Timeline, Chat,    Once,    Listed,  "Pinned messages",
            ["pinned messages", "pins", "bookmarks"]),
        Action::OpenThreads             => ("threads",               Timeline, App,     Once,    Listed,  "Threads of this room",
            ["threads", "thread list", "replies", "conversations"]),
        Action::OpenGallery             => ("gallery",               Global,   App,     Once,    Own,     "Media and files of this room",
            ["gallery", "files", "pictures", "photos", "images", "videos", "media", "attachments",
             "downloads"]),
        Action::RetryDecryption         => ("retry_decryption",      Timeline, Message, Once,    Listed,  "Try decrypting again", []),
        Action::JumpToNewest            => ("jump_to_newest",        Timeline, Chat,    Once,    Listed,  "Jump to newest", []),
        Action::JumpToOldest            => ("jump_to_oldest",        Timeline, Chat,    Once,    Listed,  "Jump to oldest",
            ["oldest", "first message", "top", "start of room", "history"]),
        Action::PlayAudio               => ("play_audio",            Timeline, Message, Once,    Listed,  "Play or stop voice and audio",
            ["sound", "voice message", "listen", "stop audio"]),
        // Only while the selected message is the one that plays.
        Action::PauseAudio              => ("pause_audio",           Timeline, Message, Once,    Listed,  "Pause or resume audio (mpv)",
            ["sound", "voice message"]),
        Action::SeekAudio(Dir::Left)    => ("audio_back",            Timeline, Message, Repeats, Never,   "Audio back 5 s (mpv)", []),
        Action::SeekAudio(Dir::Right)   => ("audio_forward",         Timeline, Message, Repeats, Never,   "Audio forward 5 s (mpv)", []),
        Action::PlaybackSpeed           => ("audio_speed",           Timeline, App,     Once,    Listed,  "Audio playback speed",
            ["playback speed", "speed", "faster", "slower", "voice message", "1.25x", "1.5x", "2x"]),
        Action::Transcribe              => ("transcribe",            Timeline, Message, Once,    Listed,  "Transcribe voice or audio",
            ["speech to text", "voice message", "whisper", "transcript"]),
        Action::TranscribeAgain         => ("transcribe_again",      Timeline, Message, Once,    Listed,  "Transcribe again", []),
        Action::TranslateAgain          => ("translate_again",       Timeline, Message, Once,    Listed,  "Translate again", []),
        Action::Translate               => ("translate",             Timeline, Message, Once,    Listed,  "Translate message",
            ["translation", "language"]),
        Action::Send                    => ("send",                  Composer, Chat,    Once,    Never,   "Send", []),
        Action::Newline                 => ("newline",               Composer, Chat,    Repeats, Own,     "Line break",
            ["newline", "new line", "insert line break", "return"]),
        Action::CancelCompose           => ("cancel_compose",        Composer, Chat,    Once,    Own,     "Cancel reply or edit", []),
        Action::ComposeInEditor         => ("compose_in_editor",     Composer, Chat,    Once,    Listed,  "Write in $EDITOR", []),
        Action::PastePicture            => ("paste_picture",         Composer, Chat,    Once,    Listed,  "Paste picture from clipboard",
            ["paste image", "screenshot", "clipboard", "attach picture"]),
        Action::PlayVoiceNote           => ("play_voice_note",       Composer, Chat,    Once,    Listed,  "Listen to waiting voice message",
            ["voice note", "listen", "play voice", "preview", "stop voice"]),
        Action::EditLast                => ("edit_last",             Composer, Chat,    Once,    Own,     "Edit your last message",
            ["edit last", "correct", "fix typo"]),
    }

    // Buttons, what carries the thing it is about, and what is offered only at times. Each is
    // named, so that the compiler asks where a new action belongs.
    without_keys {
        Action::LoginSubmit
        | Action::LoginBrowser
        | Action::LoginQr
        | Action::LoginLogout
        | Action::LoginRetry
        | Action::RecoverySubmit
        | Action::CloseModal
        | Action::Verify(_)
        | Action::Identity(_)
        | Action::OpenRoom(_)
        | Action::SelectTheme(_) => (App, Once, Never, []),
        // Found by words that depend on the setting or the button (`palette/settings.rs`,
        // `palette/rooms.rs`).
        Action::Setting(_)
        | Action::Manage(_)
        | Action::Devices(_) => (App, Once, Own, []),
        // It goes back and forward only.
        Action::SeekAudio(Dir::Up | Dir::Down) => (Message, Repeats, Never, []),
        Action::ShowCrashNote => (App, Once, Own,
            ["crash", "crash note", "last crash", "bug report", "diagnostics"]),
        Action::ReadNotice => (App, Once, Own, ["message", "invitation", "answer"]),
        Action::RestartWorker => (App, Once, Own,
            ["restart", "reconnect", "connection", "worker", "stopped", "crash"]),
        Action::ApplyUpdate => (App, Once, Own, ["reload", "update", "new build", "refresh"]),
    }
}

/// The action with this name in the config.
pub fn action_by_name(name: &str) -> Option<ActionSpec> {
    let key = name.trim().to_ascii_lowercase();
    ACTIONS.iter().copied().find(|spec| spec.name == key)
}

#[cfg(test)]
mod tests;
