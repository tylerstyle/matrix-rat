//! What the windows over the chat hold while they are open: `Modal`, one variant for each kind of
//! window, of which one is open at most. The state of a window is in `modal/`, one file for each
//! window or family of windows, or with its subject beside this file: `manage.rs` (a new chat, room
//! info), `people.rs`, `devices.rs`, `details.rs`, `gallery.rs` and others.
//!
//! Opening and closing them is in `app/popups.rs`, what a key does in the file of the subject in
//! `app/`; they are drawn in `ui/`.

mod emoji_picker;
mod login;
mod moderation;
mod pinned;
mod poll;
mod settings;
mod stickers;
mod text_window;
mod threads;

pub use emoji_picker::{
    CUSTOM_CELL, CUSTOM_CELL_TOUCH, EMOJI_CELL, EMOJI_CELL_TOUCH, EMOJI_ROW_HEIGHT_TOUCH,
    EmojiPicker, GridRowKind, MAX_BROWSER_PICKER_EMOTE_REQUESTS, Pick, QuickReactPopup,
};
pub use login::{LoginForm, RecoveryForm};
pub use moderation::{IgnoredUsersPopup, ReasonConfirmKind, ReasonConfirmPopup, ReportForm};
pub use pinned::PinnedPopup;
pub use poll::{MAX_POLL_ANSWERS, MIN_POLL_ANSWERS, PollFormPopup, PollFormSlot, PollVotePopup};
pub use settings::{Setting, SettingKind, SettingsMenu, TextSetting};
pub use stickers::StickerPicker;
pub use text_window::{CrashNotePopup, ToastPopup};
pub use threads::{NOT_LOADED as THREADS_NOT_LOADED, ThreadsLoad, ThreadsPopup};

#[derive(Clone)]
pub enum Modal {
    Login(LoginForm),
    Recovery(RecoveryForm),
    Emoji(EmojiPicker),
    /// Standalone floating Quick-React Pill opened near a message (`r` / `Action::React`).
    QuickReact(QuickReactPopup),
    Settings(SettingsMenu),
    Verify(crate::verify::VerifyPopup),
    Search(crate::app::search::SearchBar),
    Palette(crate::palette::Palette),
    /// Global full-text search across loaded rooms.
    GlobalSearch(crate::app::global_search::GlobalSearch),
    /// Join a room, start a direct chat, create a room, or invite someone.
    New(Box<crate::manage::NewPopup>),
    RoomInfo(Box<crate::manage::InfoPopup>),
    /// Profile details, shared rooms, and actions for a user.
    UserInfo(Box<crate::people::UserInfoPopup>),
    /// Account display name and avatar editor.
    OwnProfile(crate::people::OwnProfilePopup),
    /// The context menu of a message, a room, a link or the composer.
    Menu(crate::menu::Menu),
    /// Configure key bindings and preset.
    Keybinds(crate::keymap::Editor),
    /// Manage the account's ignored users list.
    IgnoredUsers(IgnoredUsersPopup),
    /// Report an offending message to the homeserver.
    Report(ReportForm),
    /// Pinned messages of the open room.
    Pinned(PinnedPopup),
    /// Moderation action confirmation with optional reason (redact other's message or ban user).
    ReasonConfirm(ReasonConfirmPopup),
    /// The account's sessions (devices).
    Sessions(Box<crate::devices::SessionsPopup>),
    /// Key backup and recovery; message keys to and from a file.
    Keys(Box<crate::devices::KeysPopup>),
    /// Create or edit a poll (`org.matrix.msc3381.poll.start`).
    PollForm(PollFormPopup),
    /// Vote or change vote in a poll (`org.matrix.msc3381.poll.response`).
    PollVote(PollVotePopup),
    /// Pick a sticker from the image packs and send it.
    Stickers(StickerPicker),
    /// Who sent a message and when, its event ID, encryption, delivery, readers and
    /// source.
    Details(Box<crate::details::DetailsPopup>),
    /// The threads of a room.
    Threads(ThreadsPopup),
    /// The account's notification keywords.
    Keywords(crate::keywords::KeywordsPopup),
    /// The people in the open room whose encryption identity changed.
    Identities(crate::identity::IdentitiesPopup),
    /// What the app found where it runs, for a bug report.
    Doctor(Box<crate::doctor::Popup>),
    /// Sanitized local crash note saved from a previous run (`Action::ShowCrashNote`).
    CrashNote(CrashNotePopup),
    /// The messages saved for later, of all rooms, and the form that sets a reminder.
    Saved(crate::saved::SavedPopup),
    /// An archive of a room being asked for and written, or a summary of what is
    /// unread being made and shown.
    Collect(crate::app::collect::Popup),
    /// A room's pictures, videos and files.
    Gallery(Box<crate::gallery::GalleryPopup>),
    /// Full text of a status-line toast that did not fit on one phone row.
    Toast(ToastPopup),
}

/// Hand-written, so that a new kind of popup is added here by hand: each one holds
/// something private (what was typed, names, ids, messages), and its own `Debug` must
/// keep that out of logs before it can be shown here.
impl std::fmt::Debug for Modal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, popup): (&str, &dyn std::fmt::Debug) = match self {
            Self::Login(popup) => ("Login", popup),
            Self::Recovery(popup) => ("Recovery", popup),
            Self::Emoji(popup) => ("Emoji", popup),
            Self::QuickReact(popup) => ("QuickReact", popup),
            Self::Settings(popup) => ("Settings", popup),
            Self::Verify(popup) => ("Verify", popup),
            Self::Search(popup) => ("Search", popup),
            Self::Palette(popup) => ("Palette", popup),
            Self::GlobalSearch(popup) => ("GlobalSearch", popup),
            Self::New(popup) => ("New", popup),
            Self::RoomInfo(popup) => ("RoomInfo", popup),
            Self::UserInfo(popup) => ("UserInfo", popup),
            Self::OwnProfile(popup) => ("OwnProfile", popup),
            Self::Menu(popup) => ("Menu", popup),
            Self::Keybinds(popup) => ("Keybinds", popup),
            Self::IgnoredUsers(popup) => ("IgnoredUsers", popup),
            Self::Report(popup) => ("Report", popup),
            Self::Pinned(popup) => ("Pinned", popup),
            Self::ReasonConfirm(popup) => ("ReasonConfirm", popup),
            Self::Sessions(popup) => ("Sessions", popup),
            Self::Keys(popup) => ("Keys", popup),
            Self::PollForm(popup) => ("PollForm", popup),
            Self::PollVote(popup) => ("PollVote", popup),
            Self::Stickers(popup) => ("Stickers", popup),
            Self::Details(popup) => ("Details", popup),
            Self::Threads(popup) => ("Threads", popup),
            Self::Keywords(popup) => ("Keywords", popup),
            // Its rows are the app's list of people: it holds no name itself.
            Self::Identities(popup) => ("Identities", popup),
            Self::Doctor(popup) => ("Doctor", popup),
            Self::CrashNote(popup) => ("CrashNote", popup),
            Self::Saved(popup) => ("Saved", popup),
            Self::Collect(popup) => ("Collect", popup),
            Self::Gallery(popup) => ("Gallery", popup),
            Self::Toast(popup) => ("Toast", popup),
        };
        f.debug_tuple(name).field(popup).finish()
    }
}

#[cfg(test)]
pub(crate) mod tests;
