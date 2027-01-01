//! The palette's entries for rooms and spaces: to go there, and what can be done with the open one.

use super::actions::{why_not, why_not_this_room};
use super::context::PaletteContext;
use super::{Category, Entry, NOT_ALLOWED, Target, push_entry};
use crate::action::Action;
use crate::model::SpaceUnread;

const NOT_YOUR_SPACE: &str = "you may not change this space";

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

pub(super) fn collect_spaces(ctx: &PaletteContext, out: &mut Vec<Entry>) {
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
            Action::SpaceInfo.facts().words,
            None,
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
            (!can_edit).then_some(NOT_YOUR_SPACE),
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
        None,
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
            None,
            3,
        );
    }
}

pub(super) fn collect_rooms(ctx: &PaletteContext, out: &mut Vec<Entry>) {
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
            None,
            2,
        );
    }
}

/// Joining, creating, inviting and leaving: the ways in that have no key of their own.
/// ("New chat or room…" and "Room info" come from the keymap.)
pub(super) fn collect_room_management(ctx: &PaletteContext, out: &mut Vec<Entry>) {
    use crate::manage::{Click, Stage};
    // Named, so that it is plain which room is meant: with the room list focused it
    // is the one under the cursor, not the open one.
    let (name, kind) = match &ctx.target {
        Some((name, kind)) => (crate::text::truncate(name, 30), Some(*kind)),
        None => ("this room".to_owned(), None),
    };
    let not_this_room = why_not_this_room(ctx);
    let invite_title = match ctx.may_not_invite {
        true => format!("Invite someone to {name}…{NOT_ALLOWED}"),
        false => format!("Invite someone to {name}…"),
    };
    let favourite_title = format!("Favourite on/off for {name}");
    let low_priority_title = format!("Low priority on/off for {name}");
    let leave_title = match kind {
        Some(crate::model::RoomKind::Invite) => format!("Decline the invitation to {name}…"),
        Some(crate::model::RoomKind::Knock) => format!("Withdraw join request for {name}…"),
        _ => format!("Leave {name}…"),
    };
    let entries: [(Action, &str, &[&str], Option<&str>); 7] = [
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
            None,
        ),
        (
            Action::Manage(Click::Stage(Stage::Direct)),
            "Start a direct chat…",
            &["message a person", "dm", "private message", "user"],
            None,
        ),
        (
            Action::Manage(Click::Stage(Stage::Create)),
            "Create a room…",
            &["new room", "make a room"],
            None,
        ),
        (
            Action::InviteUser,
            &invite_title,
            Action::InviteUser.facts().words,
            why_not(Action::InviteUser, ctx),
        ),
        (
            Action::Manage(Click::Favourite),
            &favourite_title,
            &["favorite", "star", "pin room"],
            not_this_room,
        ),
        (
            Action::Manage(Click::LowPriority),
            &low_priority_title,
            &["low priority", "demote", "quiet"],
            not_this_room,
        ),
        (
            Action::LeaveRoom,
            &leave_title,
            Action::LeaveRoom.facts().words,
            why_not(Action::LeaveRoom, ctx),
        ),
    ];
    for (action, title, aliases, why_not) in entries {
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title,
            ctx.keymap.label_for(action).map(str::to_owned),
            title,
            aliases,
            why_not,
            1,
        );
    }
    let facts = &ctx.space_facts;
    let add_title = format!("Add {name} to a space…");
    let mut spaces: Vec<(Action, String, &[&str], Option<&str>)> = vec![
            (
                Action::Manage(Click::Stage(Stage::CreateSpace)),
                "Create a space…".to_owned(),
                &["new space", "make a space"],
                None,
            ),
            (
                Action::Manage(Click::AddToSpace),
                add_title,
                &["put in a space", "space"],
                not_this_room
                    .or((!facts.can_add_room)
                        .then_some("there is no space that you could put it into")),
            ),
        ];
    if let Some((space, can_edit)) = &facts.selected {
        spaces.push((
            Action::Manage(Click::RemoveFromSpace),
            format!("Remove {name} from {}…", crate::text::truncate(space, 30)),
            &["take out of the space", "space"],
            not_this_room
                .or((!facts.in_selected).then_some("it is not in this space"))
                .or((!can_edit).then_some(NOT_YOUR_SPACE)),
        ));
    }
    for (action, title, aliases, why_not) in spaces {
        push_entry(
            out,
            Target::Action(action),
            Category::Action,
            title.clone(),
            None,
            title,
            aliases,
            why_not,
            1,
        );
    }
}
