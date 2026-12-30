//! Rooms, as the app knows them while a window is about one: the addresses that people type or
//! paste (`address.rs`), and what the two windows hold, "New chat or room" (`new_room.rs`,
//! inviting in `invite.rs`) and "Room info" (`info.rs`, its rows, settings and questions about
//! people beside it). Here is what both share: what can be clicked in them, and a few words that
//! both say.
//!
//! What their keys do is in `app/rooms.rs` and `app/rooms/`, what they look like in
//! `ui/roominfo.rs`. The worker's side, which carries things out, is `matrix/manage.rs`.

// Text here and in `manage/` comes from others: it is cut with `get`, `split_once` and the like,
// which cannot panic inside a letter, not sliced; a slice that is sure to fit says why.
#![cfg_attr(not(test), warn(clippy::string_slice))]

mod address;
mod info;
mod invite;
mod moderation;
mod new_room;
mod rows;
mod subviews;

use crate::matrix::NotifyLevel;

pub use address::{
    Address, VIA_MAX, clean_input, is_matrix_link, parse_address, parse_alias_local, parse_user,
};
pub(crate) use address::{checked_room_id, server_of_room, server_of_user};
pub use info::{Confirm, InfoPopup, OnTop, Pending, SpaceRef};
pub use invite::{PAST_NOT_YET, invited_text, invited_without_text};
pub use moderation::{BanPrompt, OTHER_ROLES, RoleAsks, RoleChooser, member_role_display};
pub use new_room::{BrowseTarget, DIR_FALLBACK, NAME_MAX, NewPopup, PreviewButton, Stage};
pub use rows::InfoRow;
pub use subviews::{
    AddressEntry, BRIDGED_NO_UPGRADE, NO_SPACE_CHOSEN, NO_UPGRADE_RIGHTS, PERMISSIONS_NOT_YET,
    PermAction, RoomSetting, SettingSubview, SpaceChoice, UNKNOWN_SPACE, UPGRADED_ALREADY,
    address_entries, normalize_alias_input, space_choices, validate_permissions_draft,
};

#[cfg(test)]
pub use invite::ACCEPTED_READ_PAST;
#[cfg(test)]
pub use new_room::MESSAGE_MAX;

/// The longest text any of the one-line inputs of the room popups takes.
pub const FIELD_MAX: usize = 1024;

/// Something in the room popups that can be clicked. Keys do the same through these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Show this stage of the "new" popup, opening it if need be.
    Stage(Stage),
    /// Put the cursor into this slot of the form.
    Slot(usize),
    /// Flip the switch in this slot of the form.
    Flip(usize),
    /// The form's button.
    Submit,
    /// A row of the room info view: select it and do what it does.
    Row(usize),
    /// A row of the room info view: change its value by this step.
    Step(usize, i8),
    /// Select a row of the room info view without doing anything.
    Select(usize),
    /// Direct chat with the selected member.
    MemberChat,
    /// Remove the selected member from the room (asks first).
    MemberRemove,
    /// Open the ban prompt for the selected member.
    MemberBan,
    /// Unban the selected banned member (asks first).
    MemberUnban,
    /// Open the role chooser for the selected member.
    MemberRole,
    /// Pick an option inside the open role chooser.
    RoleOption(usize),
    /// Ignore or stop ignoring the selected member (asks first).
    MemberIgnore,
    /// Accept the selected incoming knock request.
    KnockAccept,
    /// Decline the selected incoming knock request (asks first).
    KnockDecline,
    /// Open the ban prompt for the selected incoming knock request.
    KnockBan,
    /// Favourite on or off for the room in question, without a popup.
    Favourite,
    /// Low priority on or off for the room in question, without a popup.
    LowPriority,
    /// Pick a room directory search result.
    BrowseRow(usize),
    /// Show the room whose address is in Browse's search field.
    BrowseAddress,
    /// Click a button in the room preview screen.
    PreviewBtn(usize),
    /// Open the room info for the open room, whatever has the focus (its name was clicked).
    OpenInfo,
    /// Pick an option inside a setting choice subview (JoinRule or History).
    SettingChoice(usize),
    /// Focus or activate a slot/button inside a Room Settings subview.
    SettingSlot(usize),
    /// Highlight an address entry inside the Addresses subview.
    AddressRow(usize),
    /// Promote an address entry to main canonical alias.
    AddressMakeMain(usize),
    /// Publish a local-only address as an alternate address.
    AddressPublishAlt(usize),
    /// Unpublish a canonical or alternate address.
    AddressUnpublish(usize),
    /// Delete a local address on our own homeserver.
    AddressDeleteLocal(usize),
    /// Set a permission threshold `(action_index, power_level)`.
    PermSet(usize, i64),
    /// Pick a space to put the room in question into.
    AddToSpace,
    /// Take the room in question out of the space the room list is narrowed to
    /// (shown in its room info, which asks first).
    RemoveFromSpace,
    /// Pick a room to put into the space the room list is narrowed to.
    AddRoomToSpace,
    /// Open the selected room of a space, or preview it if we are not in it.
    ChildOpen,
    /// Suggested on or off for the selected room of a space.
    ChildSuggest,
    /// Take the selected room out of the space (asks first).
    ChildRemove,
}

/// What a question calls the second press that says yes. `touch`: the key bar is shown, and
/// the user has tapped the row.
pub fn enter_or_tap(touch: bool) -> &'static str {
    if touch { "Tap" } else { "Enter" }
}

/// A question as it is put to the user: all its words, and the beginning of them that has to be read
/// whole before any answer counts. A narrow window may cut the rest.
pub struct Ask {
    pub words: String,
    pub whole: String,
}

impl Ask {
    /// Of one in which only the keys have to be, see [`confirm_keys`].
    pub fn of(words: String) -> Self {
        let whole = confirm_keys(&words).to_owned();
        Self { words, whole }
    }
}

/// The part of a confirmation that names the keys: `prompt` up to its first `·`.
pub fn confirm_keys(prompt: &str) -> &str {
    prompt.split('·').next().unwrap_or(prompt).trim_end()
}

pub fn notify_label(level: NotifyLevel) -> &'static str {
    match level {
        NotifyLevel::All => "All messages",
        NotifyLevel::Mentions => "Mentions only",
        NotifyLevel::Mute => "Muted",
    }
}

#[cfg(test)]
mod tests;
