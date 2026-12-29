//! Everything the user can ask the app to do. Keys, mouse clicks and (later) the command
//! palette all resolve to an `Action`, so they can never drift apart.

#[cfg(test)]
pub mod table;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Pane {
    Sidebar,
    Timeline,
    Composer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    Suspend,
    FocusNext,
    FocusPrev,
    Focus(Pane),
    FocusDir(Dir),
    FocusRoomFilter,
    ToggleHelp,
    CycleTheme,
    /// Hide the room list, or show it again: one pane fills the window, as it does
    /// by itself in a narrow one.
    ToggleSidebar,
    /// Esc: close, cancel or step back, whichever applies.
    Back,
    /// Close the chat: no room is open afterwards and the room list is shown, with
    /// the focus (what `Back` does at its last step; the "Rooms" label of the rooms
    /// bar).
    CloseChat,
    PageUp,
    PageDown,
    JumpToNewest,

    SidebarUp,
    SidebarDown,
    SidebarOpen,

    SelectOlder,
    SelectNewer,
    Reply,
    Edit,
    React,
    Delete,
    /// Delete the selected message (one's own too) with a reason: asks for it first.
    DeleteWithReason,
    Copy,
    /// Copy the content of a fenced code block of the selected message (asks which
    /// when there are several).
    CopyCode,
    Open,
    /// Save the selected picture or file and hand it to the desktop's program for it
    /// (for a picture: the system's viewer instead of the one in here).
    OpenExternal,
    /// Jump to the message the selected one replies to.
    JumpToReply,

    Send,
    Newline,
    CancelCompose,
    /// In an empty composer: edit the user's own latest message. With text in it (or
    /// no such message) it does what `SelectOlder` does, so both can share a key.
    EditLast,
    /// Write the draft in `$VISUAL` / `$EDITOR`, and take the result back into the
    /// composer (it is not sent).
    ComposeInEditor,

    OpenEmoji,
    AcceptInvite,
    DeclineInvite,
    WithdrawKnock,
    LoginSubmit,
    LoginBrowser,
    /// "Log in with a QR code" on the login screen: a device that is logged in scans it.
    LoginQr,
    /// "Log out" on the re-authenticate form (asked once, then confirmed).
    LoginLogout,
    /// "Try again" on the login screen of a start that could not open the saved
    /// session: the restore runs again.
    LoginRetry,
    RecoverySubmit,
    /// Esc on a popup.
    CloseModal,
    OpenSettings,
    /// Verify this device with another of the user's devices (or offer what fits:
    /// the recovery key, or setting up cross-signing).
    StartVerification,
    /// Open the room above or below the open one in the list, from anywhere.
    RoomPrev,
    RoomNext,
    /// Open the room whose notifications are the newest (the leftmost one of the
    /// rooms bar); pressed again, the next one.
    RoomActive,
    /// Find text in the open room.
    Search,
    /// Search messages across all joined rooms (local index).
    SearchEverywhere,
    /// Narrow the room list to the next or previous space ("all rooms" in between).
    SpaceNext,
    SpacePrev,
    /// Show the info of the space the room list is narrowed to, with its rooms.
    SpaceInfo,
    /// Toggle the "unread only" quick filter in the room list.
    FilterUnread,
    /// Toggle the "people / direct chats only" quick filter in the room list.
    FilterPeople,
    /// Save the selected message's file or picture to the download folder.
    Save,
    /// A control of the device verification popup.
    Verify(crate::verify::Button),
    /// Show the selected message's thread (or start one) in the messages pane.
    OpenThread,
    /// Leave the thread and return to the room.
    CloseThread,
    /// Start attaching a file: puts `/upload ` into the composer.
    Attach,
    /// Record a voice message with the microphone (or stop the recording).
    RecordVoice,
    /// Attach the picture the desktop's clipboard holds (a terminal pastes only text).
    PastePicture,
    /// Open the command palette.
    OpenPalette,
    /// Open a room by its index in `App::rooms`.
    OpenRoom(usize),
    /// Select a theme by its index in `App::theme_names`.
    SelectTheme(usize),
    /// Trigger a setting toggle or action from outside the settings popup.
    Setting(crate::modal::Setting),
    /// Open the chooser: join a room, start a direct chat, or create a room.
    NewRoom,
    /// Show the details and members of the open room (in the room list: the one
    /// under the cursor).
    RoomInfo,
    /// Ask whether to leave that room (shown in its room info).
    LeaveRoom,
    /// Invite someone to that room.
    InviteUser,
    /// A control of the room popups.
    Manage(crate::manage::Click),
    /// Open the menu of what has the focus: the selected message, the room under the
    /// cursor, or the composer.
    ContextMenu,
    /// Jump to the oldest loaded message in the timeline.
    JumpToOldest,
    /// Move the room-list cursor to the first visible room.
    SidebarTop,
    /// Move the room-list cursor to the last visible room.
    SidebarBottom,
    /// Go to the "new" line of the open room: the first message that was unread
    /// when the room was opened.
    JumpToUnread,
    /// Mark the open room as read if it shows as unread, else as unread.
    ToggleUnread,
    /// Mark every room as read.
    MarkAllRead,
    /// Pin or unpin the selected message.
    PinMessage,
    /// Open the room's pinned messages popup.
    OpenPinned,
    /// List the threads of the room (in the room list: the one under the cursor).
    OpenThreads,
    /// List the pictures, videos and files of that room, newest first (the gallery).
    OpenGallery,
    /// Forward the selected message to another room.
    ForwardMessage,
    /// A control of the sessions popup or the key backup popup. `Export` and
    /// `Import` also open the key backup popup at that form.
    Devices(crate::devices::Click),
    /// Look once more for the key of the selected message, which could not be
    /// decrypted.
    RetryDecryption,
    /// Open profile details for the selected sender or target user.
    UserInfo,
    /// Show the selected message's details: who sent it and when exactly, its event
    /// ID, encryption, delivery, who read it, and its source.
    MessageDetails,
    /// Open the poll creation form for the active room or thread.
    CreatePoll,
    /// Open the sticker picker for the active room or thread.
    OpenStickers,
    /// Play the selected voice or audio message in here, or stop it (also: stop what
    /// plays, with no such message selected).
    PlayAudio,
    /// Listen to the waiting voice message in the composer, or stop listening to it.
    PlayVoiceNote,
    /// Pause or resume what plays (mpv only).
    PauseAudio,
    /// Jump back (`Left`) or forward (`Right`) in what plays (mpv only).
    SeekAudio(Dir),
    /// Cycle voice and audio playback speed (`1× → 1.25× → 1.5× → 2×`).
    PlaybackSpeed,
    /// Transcribe the selected voice or audio message with a local program: the text
    /// goes under it, for the user only. Again: stop it, hide the text, show it.
    Transcribe,
    /// Translate the selected message with the user's command, in the same manner.
    Translate,
    /// Make the transcript or the translation that is under the selected message
    /// anew (the model, the command or the language may have changed).
    TranscribeAgain,
    TranslateAgain,
    /// Save the selected message for later, or take it off the saved list.
    SaveForLater,
    /// Set a reminder for the selected message (which saves it), or change it.
    RemindMe,
    /// Open the list of saved messages and their reminders, of all rooms.
    OpenSaved,
    /// Show what the app found where it runs (terminal, pictures, the desktop's
    /// helpers, keys, config), to be copied into a bug report.
    Doctor,
    /// Open the local crash note saved from a previous run (`Modal::CrashNote`).
    /// Offered only when a valid crash note exists.
    ShowCrashNote,
    /// Open what has to be read (`Modal::Toast`) and waits until nothing is typed any more.
    /// Offered only while something waits.
    ReadNotice,
    /// Restart the stopped Matrix connection worker immediately (resets the automatic
    /// restart budget). Offered in the command palette and status-bar pill when the
    /// worker stopped unexpectedly.
    RestartWorker,
    /// Write the messages of the room (the open one; in the room list the one under
    /// the cursor) to a Markdown file: asks how far back first, and says that it is
    /// text only.
    ArchiveRoom,
    /// Summarise what is unread in that room with the user's summary command, for
    /// the user alone.
    CatchUp,
    /// Tell the waiting browser service worker to activate the new build and reload.
    /// Browser-only (never bound in keymaps or offered in the terminal).
    ApplyUpdate,
    /// Open the active or ringing call's `matrix.to` permalink in the browser.
    OpenCall,
    /// Decline an incoming ringing call (`m.rtc.notification`).
    DeclineCall,
    /// Switch back to the most recently visited room (skipping left rooms).
    LastRoom,
    /// Pre-fill `/goto ` in the composer (stashing any existing draft) to jump to a date.
    JumpToDate,
    /// Pre-fill `/notice ` in the composer (stashing any existing draft) to send a notice.
    SendNotice,
    /// Go to the room the open room continues in (it was upgraded or replaced): joins it
    /// first if need be. Only ever joined by this action, never on its own.
    GoToNewRoom,
    /// Go back to the room the open room continues (the room it was upgraded from).
    GoToOldRoom,
    /// List the people in the open room whose encryption identity changed (the
    /// banner's text and its "Details").
    IdentityChanges,
    /// Accept the new identity of the one person in the open room whose identity
    /// changed (with several, it lists them).
    AcceptIdentity,
    /// Withdraw the verification of the one person in the open room whose verified
    /// identity changed (with several, it lists them).
    WithdrawVerification,
    /// A control of the list of people whose identity changed.
    Identity(crate::identity::Click),
}

impl Action {
    /// Whether it opens only where no popup is, but takes the find bar's place: a phone's
    /// key bar stays in use beside the find bar, and so do these keys.
    pub fn replaces_find_bar(self) -> bool {
        matches!(self, Action::OpenPalette | Action::OpenSettings)
    }

    /// Whether it goes on while its key is held down: every time it comes again it is one step
    /// farther, through what may be long, or one more line of what is written. Everything else is
    /// done once for each press, however long that is (`App::perform_by`).
    ///
    /// Every action is named, so that a new one has to be placed.
    pub fn goes_on_while_held(self) -> bool {
        match self {
            // Through the messages, the rooms, the spaces and what plays.
            Action::PageUp
            | Action::PageDown
            | Action::SelectOlder
            | Action::SelectNewer
            | Action::SidebarUp
            | Action::SidebarDown
            | Action::RoomPrev
            | Action::RoomNext
            | Action::SpaceNext
            | Action::SpacePrev
            | Action::SeekAudio(_)
            | Action::Newline => true,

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
            | Action::JumpToNewest
            | Action::SidebarOpen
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
            | Action::Send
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
            | Action::OpenPalette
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
            | Action::ShowCrashNote
            | Action::ReadNotice
            | Action::RestartWorker
            | Action::ArchiveRoom
            | Action::CatchUp
            | Action::ApplyUpdate
            | Action::OpenCall
            | Action::DeclineCall
            | Action::LastRoom
            | Action::JumpToDate
            | Action::SendNotice
            | Action::GoToNewRoom
            | Action::GoToOldRoom
            | Action::IdentityChanges
            | Action::AcceptIdentity
            | Action::WithdrawVerification
            | Action::Identity(_) => false,
        }
    }

    /// Whether the action is about the open chat: its messages, its composer, or the
    /// room as the one that is open. With no chat open (see `App::close_chat`) there
    /// is nothing for it to act on, so it is not performed and the command palette
    /// does not offer it. Actions about the room under the room list's cursor, and
    /// everything that opens a room, are not among them.
    ///
    /// Every action is named, so that a new one has to be placed.
    pub fn needs_open_chat(self) -> bool {
        match self {
            // Going to the messages or the composer, and moving in the messages.
            Action::FocusNext
            | Action::FocusPrev
            | Action::Focus(Pane::Timeline | Pane::Composer)
            | Action::FocusDir(Dir::Right | Dir::Up | Dir::Down)
            | Action::PageUp
            | Action::PageDown
            | Action::JumpToNewest
            | Action::JumpToOldest
            | Action::JumpToUnread
            | Action::SelectOlder
            | Action::SelectNewer
            // The selected message.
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
            | Action::Save
            | Action::OpenThread
            | Action::CloseThread
            | Action::PinMessage
            | Action::ForwardMessage
            | Action::RetryDecryption
            | Action::UserInfo
            | Action::MessageDetails
            | Action::SaveForLater
            | Action::RemindMe
            // The composer.
            | Action::Send
            | Action::Newline
            | Action::CancelCompose
            | Action::EditLast
            | Action::ComposeInEditor
            | Action::OpenEmoji
            | Action::Attach
            | Action::RecordVoice
            | Action::PlayVoiceNote
            | Action::PastePicture
            | Action::CreatePoll
            | Action::OpenStickers
            // What plays belongs to the open room.
            | Action::PlayAudio
            | Action::PauseAudio
            | Action::SeekAudio(_)
            | Action::Transcribe
            | Action::TranscribeAgain
            | Action::TranslateAgain
            | Action::Translate
            // The room as the open one.
            | Action::AcceptInvite
            | Action::DeclineInvite
            | Action::WithdrawKnock
            | Action::Search
            | Action::JumpToDate
            | Action::SendNotice
            | Action::ToggleUnread
            | Action::OpenPinned
            | Action::GoToNewRoom
            | Action::GoToOldRoom
            | Action::IdentityChanges
            | Action::AcceptIdentity
            | Action::WithdrawVerification
            | Action::CloseChat => true,

            Action::Quit
            | Action::Suspend
            | Action::Focus(Pane::Sidebar)
            | Action::FocusDir(Dir::Left)
            | Action::FocusRoomFilter
            | Action::ToggleHelp
            | Action::CycleTheme
            | Action::ToggleSidebar
            | Action::Back
            | Action::SidebarUp
            | Action::SidebarDown
            | Action::SidebarOpen
            | Action::SidebarTop
            | Action::SidebarBottom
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
            | Action::SpaceNext
            | Action::SpacePrev
            | Action::SpaceInfo
            | Action::FilterUnread
            | Action::FilterPeople
            | Action::Verify(_)
            | Action::OpenPalette
            | Action::OpenRoom(_)
            | Action::SelectTheme(_)
            | Action::Setting(_)
            | Action::NewRoom
            | Action::RoomInfo
            | Action::LeaveRoom
            | Action::InviteUser
            | Action::Manage(_)
            | Action::ContextMenu
            | Action::MarkAllRead
            | Action::OpenThreads
            | Action::OpenGallery
            | Action::ArchiveRoom
            | Action::CatchUp
            | Action::Devices(_)
            // The list is open already, and what it acts on is a person, in every room.
            | Action::Identity(_)
            // The saved messages are those of all rooms.
            | Action::OpenSaved
            // About the app and the terminal, not about a room.
            | Action::Doctor
            | Action::ShowCrashNote
            | Action::ReadNotice
            | Action::RestartWorker
            | Action::ApplyUpdate
            // Calls can ring session-wide (even across rooms or when chat is closed).
            | Action::OpenCall
            | Action::DeclineCall
            | Action::LastRoom
            | Action::PlaybackSpeed => false,
        }
    }
}
