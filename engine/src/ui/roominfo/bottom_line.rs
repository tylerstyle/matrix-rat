//! What the last line of Room info says ([`status_text`]). A question that is open comes before all
//! else, then what is being done, what went wrong and what is done; otherwise it says how to go on
//! in what is open, or what the selected row is for. The words of the questions are in
//! [`confirm_prompt`]; before a room is left, the window says more
//! ([`InfoPopup::ways_to_ask_to_leave`]). A page of the settings has such a line, too, with words
//! of its own ([`subview_status`]).

use ratatui::Frame;
use ratatui::layout::Rect;

use crate::app::App;
use crate::manage::{Confirm, InfoPopup, InfoRow, RoomSetting, enter_or_tap};
use crate::matrix::{RoomKnockRequest, RoomMember, SpaceChild};
use crate::text::sanitize_line;
use crate::theme::Role;
use crate::ui::form::News;
use crate::ui::modal::draw_last_row;

/// What `question` says. The keys come first, up to the `·`: a narrow window may cut the
/// explanation, never them (see `confirm_keys`). (Before leaving, the window says what is lost, too:
/// [`InfoPopup::ways_to_ask_to_leave`].)
pub(in crate::ui) fn confirm_prompt(info: &InfoPopup, question: &Confirm, touch: bool) -> String {
    let name = |user_id: &String| info.label(user_id);
    let key = if touch { "Tap" } else { "Del" };
    let enter = enter_or_tap(touch);
    let click = if touch { "Tap" } else { "Click" };
    match question {
        Confirm::Leave => info.leave_confirm(None, touch),
        Confirm::Remove(user_id) => format!(
            "{key} again to remove, Esc to keep · {} will be out of the room",
            name(user_id)
        ),
        Confirm::DeclineKnock(user_id) => format!(
            "{key} again to decline, Esc to keep · {} will not be invited",
            name(user_id)
        ),
        Confirm::Unban(user_id) => format!(
            "{key} again to unban, Esc to keep · {} will be allowed back",
            name(user_id)
        ),
        Confirm::Ignore(user_id) => format!(
            "Confirm ignore, Esc to stay · {}'s messages and invites will be hidden",
            name(user_id)
        ),
        Confirm::Unignore(user_id) => format!(
            "Confirm unignore, Esc to stay · {}'s messages will show again",
            name(user_id)
        ),
        // (Its button alone answers it: Enter on the row opens user info.)
        Confirm::NewChat(user_id) => format!(
            "{click} again to start one, Esc to stay · no chat with {} yet; they get an invitation",
            name(user_id)
        ),
        Confirm::RemoveFromSpace(_) => format!(
            "{enter} again to remove, Esc to keep · {} will no longer list this room",
            info.in_space
                .as_ref()
                .map_or("the space", |space| space.name.as_str())
        ),
        Confirm::RemoveChild(room_id) => format!(
            "{key} again to remove, Esc to keep · {} will no longer be in this space",
            info.children()
                .iter()
                .find(|child| child.room_id == *room_id && !child.name.is_empty())
                .map_or("the room", |child| child.name.as_str())
        ),
    }
}

/// The bottom line: what is being asked (`question`), what is under way, what went wrong, or
/// what the selected row is for. `joined`: whether we are in the selected room of a space.
pub(super) fn status_text(
    app: &App,
    info: &InfoPopup,
    question: Option<&str>,
    current: Option<InfoRow>,
    joined: Option<bool>,
) -> (String, Role) {
    let (text, role) = status(info, question, current, joined, app.key_bar);
    (app.or_unreached(text), role)
}

fn status(
    info: &InfoPopup,
    question: Option<&str>,
    current: Option<InfoRow>,
    joined: Option<bool>,
    touch: bool,
) -> (String, Role) {
    // First, always: a question that can be answered must be the thing on screen.
    if let Some(question) = question {
        return (crate::text::sanitize_line(question), Role::Error);
    }
    if let Some(busy) = info.busy {
        return (busy.to_owned(), Role::Muted);
    }
    if let Some(error) = &info.error {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if let Some(notice) = &info.notice {
        return (crate::text::sanitize_line(notice), Role::StatusOk);
    }
    let members_error = info.details.as_ref().and_then(|d| d.members_error.as_ref());
    if let (Some(error), Some(InfoRow::Member(_))) = (members_error, current) {
        return (crate::text::sanitize_line(error), Role::Error);
    }
    if info.on_top.field().is_some() {
        return ("Enter to save, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.reason().is_some() {
        return ("Enter to ban, Esc to cancel".to_owned(), Role::Muted);
    }
    if info.on_top.roles().is_some() {
        return (
            "↑↓ choose · Enter apply · Esc cancel".to_owned(),
            Role::Muted,
        );
    }
    if info.guard.nobody() {
        // (Nothing has gone where nothing was there yet, or nobody is found.)
        let gone = !info.opening() && !info.typing_blind();
        let words = if gone { "That entry is gone." } else { "" };
        return (words.to_owned(), Role::Muted);
    }
    let text = match current {
        Some(InfoRow::Favourite) => "Favourites are listed first in the room list.",
        Some(InfoRow::LowPriority) => "Low priority rooms are listed last in the room list.",
        Some(InfoRow::Notify) => "←→ choose which messages here notify you.",
        Some(InfoRow::Name | InfoRow::Topic) => "Enter to edit.",
        Some(InfoRow::Pinned) => "View and jump to pinned messages.",
        Some(InfoRow::Gallery) => "The pictures, videos and files sent here, newest first.",
        Some(InfoRow::Invite) => "Invite someone by user ID.",
        Some(InfoRow::OwnName) => "Set a display name just for this room (clear for default).",
        Some(InfoRow::AddToSpace) => "Pick one of your spaces to put this room into.",
        Some(InfoRow::RemoveFromSpace) => {
            return match &info.in_space {
                Some(space) if space.can_edit => (
                    format!("Takes this room out of {}; nobody leaves it.", space.name),
                    Role::Muted,
                ),
                Some(space) => (
                    format!(
                        "Read-only: you are not allowed to change the rooms of {}.",
                        space.name
                    ),
                    Role::Muted,
                ),
                None => (String::new(), Role::Muted),
            };
        }
        Some(InfoRow::AddChild) => {
            if info.can_edit_children() {
                "Pick one of your rooms to put into this space."
            } else {
                "Read-only: you are not allowed to add rooms to this space."
            }
        }
        Some(row @ InfoRow::Child(_)) => match info.child(row) {
            Some(child) => {
                return (
                    child_hint(child, joined.unwrap_or(false), info.can_edit_children()),
                    Role::Muted,
                );
            }
            None => "",
        },
        Some(row @ InfoRow::ImagePack(_)) => match info.image_pack(row) {
            Some(pack) if pack.is_enabled_globally => "Used in all rooms — Enter to use only here.",
            Some(_) => "Use this pack in all rooms — Enter to turn on.",
            None => "",
        },
        Some(InfoRow::Leave) if info.pending() => "",
        Some(InfoRow::Leave) => "Leaving also removes the room and its history from this device.",
        Some(InfoRow::SettingsToggle) => {
            if info.settings_open {
                "Enter or ← to collapse room settings."
            } else {
                "Enter or → to expand room settings."
            }
        }
        Some(InfoRow::Setting(setting)) => {
            let editable = info.setting_editable(setting);
            match setting {
                RoomSetting::JoinRule => {
                    if let Some(why) = info.join_rule_locked() {
                        why
                    } else if editable {
                        "Enter to choose who can join, also through a space."
                    } else {
                        "Read-only: you do not have permission to change who can join."
                    }
                }
                RoomSetting::GuestAccess => match info.guests.value() {
                    Some(Err(why)) => return (why.clone(), Role::Muted),
                    Some(Ok(_)) | None if editable => {
                        "Enter to choose whether guests, who have no account of their own, may join."
                    }
                    Some(Ok(_)) | None => {
                        "Read-only: you do not have permission to change guest access."
                    }
                },
                RoomSetting::Directory => match info.listed.value() {
                    None => "Asking the server whether it lists this in its public directory…",
                    Some(Err(why)) => {
                        return (format!("{why} · Enter to ask again"), Role::Muted);
                    }
                    Some(Ok(true)) => {
                        "Enter or Space to take this off your homeserver's public directory."
                    }
                    Some(Ok(false)) if info.listing_doubtful() => {
                        "Enter to list this in the public directory. The server may refuse: most ask for a moderator."
                    }
                    Some(Ok(false)) => "Enter to list this in your homeserver's public directory.",
                },
                RoomSetting::History => {
                    if editable {
                        "Enter to choose who can read future message history."
                    } else {
                        "Read-only: you do not have permission to change history visibility."
                    }
                }
                RoomSetting::Encryption => {
                    if info.details.as_ref().and_then(|d| d.encrypted) == Some(true) {
                        "End-to-end encryption is on and cannot be turned off."
                    } else if editable {
                        "Enter to turn encryption on permanently (requires typing ENCRYPT)."
                    } else {
                        "Read-only: you do not have permission to enable encryption."
                    }
                }
                RoomSetting::Picture => {
                    if editable {
                        "Enter to set or remove the room picture."
                    } else {
                        "Read-only: you do not have permission to change the room picture."
                    }
                }
                RoomSetting::Addresses => {
                    if editable {
                        "Enter to manage main, alternate, and local room addresses."
                    } else {
                        "Enter to view addresses (read-only: you cannot edit room addresses)."
                    }
                }
                RoomSetting::Direct => {
                    "Enter or Space to mark or unmark this room as a direct chat."
                }
                RoomSetting::Permissions => {
                    if editable {
                        "Enter to change who can send, invite, kick, ban, redact, and edit."
                    } else {
                        "Enter to view who can send, invite, kick, ban, redact, and edit."
                    }
                }
                RoomSetting::Upgrade => match info.upgrade_refused() {
                    None if editable => {
                        "Enter to move this room to a new room of the server's current version."
                    }
                    None => "",
                    Some(crate::manage::NO_UPGRADE_RIGHTS) => {
                        "Read-only: you do not have permission to upgrade this room."
                    }
                    Some(why) => why,
                },
            }
        }
        Some(row @ InfoRow::KnockRequest(_)) => match info.knock_request(row) {
            Some(req) => return (knock_hint(req, touch), Role::Muted),
            None => "",
        },
        Some(row @ InfoRow::Member(_)) => match info.member(row) {
            Some(member) if member.own => {
                if member.role_editable {
                    "Alt-R: change your role"
                } else {
                    "This is you."
                }
            }
            Some(member) if member.banned => {
                if member.unbannable {
                    "Del: unban · Alt-I: ignore/unignore"
                } else {
                    "Alt-I: ignore/unignore"
                }
            }
            Some(member) => {
                return (member_hint(member), Role::Muted);
            }
            None => "",
        },
        None => "",
    };
    (text.to_owned(), Role::Muted)
}

fn child_hint(child: &SpaceChild, joined: bool, can_edit: bool) -> String {
    let mut parts = vec![if joined {
        "Enter: open"
    } else {
        "Enter: preview and join"
    }];
    if can_edit {
        parts.push(if child.suggested {
            "Space: not suggested"
        } else {
            "Space: suggested"
        });
        parts.push("Del: remove from the space");
    }
    parts.join(" · ")
}

fn member_hint(member: &RoomMember) -> String {
    let mut parts = vec!["Enter: user info"];
    if member.role_editable {
        parts.push("Alt-R: role");
    }
    if member.bannable {
        parts.push("Alt-B: ban");
    }
    parts.push("Alt-I: ignore/unignore");
    if member.removable {
        parts.push("Del: remove");
    }
    parts.join(" · ")
}

fn knock_hint(req: &RoomKnockRequest, touch: bool) -> String {
    let mut parts = Vec::new();
    if touch {
        if req.acceptable {
            parts.push("accept");
        }
        if req.declinable {
            parts.push("decline");
        }
        if req.bannable {
            parts.push("ban");
        }
        return if parts.is_empty() {
            String::new()
        } else {
            format!("Tap {}", parts.join(" / "))
        };
    }
    if req.acceptable {
        parts.push("Enter: accept");
    }
    if req.declinable {
        parts.push("Del: decline");
    }
    if req.bannable {
        parts.push("Alt-B: decline & ban");
    }
    parts.join(" · ")
}

pub(super) fn draw_subview_status(
    frame: &mut Frame,
    app: &App,
    inner: Rect,
    busy: Option<&str>,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) {
    let (text, role) = subview_status(app, busy, error, notice, default_hint);
    draw_last_row(frame, app, inner, (&text, role));
}

/// What the last line of a setting's page says: what is being done, what became of it, or how the
/// page is used.
fn subview_status(
    app: &App,
    busy: Option<&str>,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) -> (String, Role) {
    if let Some(busy) = busy {
        (busy.to_owned(), Role::Muted)
    } else if let Some(err) = error {
        (app.or_unreached(sanitize_line(err)), Role::Error)
    } else if let Some(ok) = notice {
        (sanitize_line(ok), Role::StatusOk)
    } else {
        (default_hint.to_owned(), Role::Muted)
    }
}

/// The same for a page that is laid out as a form; `error` is that of the page. What became of
/// another setting (the notice of `info`) is only told where the page gives it as its `notice`.
pub(super) fn subview_news(
    app: &App,
    info: &InfoPopup,
    error: Option<&str>,
    notice: Option<&str>,
    default_hint: &str,
) -> News {
    let error = error.or(info.error.as_deref());
    let (text, role) = subview_status(app, info.busy, error, notice, default_hint);
    News {
        text,
        role,
        kept: 1,
    }
}

#[cfg(test)]
mod tests;
