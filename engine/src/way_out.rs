//! The three ways out of a room, and what the user reads about each.
//!
//! One row of the room info and one command ([`ManageCmd::Leave`](crate::matrix::ManageCmd))
//! serve for all three: whoever is in a room leaves it, whoever is invited declines, and whoever
//! asked to join takes the request back. To the user these are different things. So the words
//! that tell of one stand here together: while it is under way, when it worked, when it did not,
//! and when nobody knows.
//!
//! Which of them it is has to be asked before it begins. Afterwards every room is one that was
//! left, whatever it was before.

use crate::matrix::PreviewMembership;
use crate::model::RoomKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WayOut {
    Leave,
    Decline,
    Withdraw,
}

/// By the room list, which has invitations and requests to join apart.
impl From<RoomKind> for WayOut {
    fn from(kind: RoomKind) -> Self {
        match kind {
            RoomKind::Invite => Self::Decline,
            RoomKind::Knock => Self::Withdraw,
            RoomKind::Favourite | RoomKind::Person | RoomKind::Room | RoomKind::LowPriority => {
                Self::Leave
            }
        }
    }
}

/// By what we are to the room.
impl From<PreviewMembership> for WayOut {
    fn from(membership: PreviewMembership) -> Self {
        match membership {
            PreviewMembership::Invited => Self::Decline,
            PreviewMembership::Knocked => Self::Withdraw,
            PreviewMembership::Joined | PreviewMembership::Banned | PreviewMembership::None => {
                Self::Leave
            }
        }
    }
}

impl WayOut {
    /// While it is under way.
    pub fn busy(self) -> &'static str {
        match self {
            Self::Leave => "Leaving…",
            Self::Decline => "Declining…",
            Self::Withdraw => "Withdrawing…",
        }
    }

    /// When it worked. `name`: the room's, if that is still known.
    pub fn worked(self, name: Option<&str>) -> String {
        let name = name.filter(|name| !crate::text::is_blank(name));
        match (self, name) {
            (Self::Leave, Some(name)) => format!("Left {name}"),
            (Self::Leave, None) => "Left the room".to_owned(),
            (Self::Decline, Some(name)) => format!("Declined {name}"),
            (Self::Decline, None) => "Invitation declined".to_owned(),
            (Self::Withdraw, Some(name)) => format!("Join request withdrawn: {name}"),
            (Self::Withdraw, None) => "Join request withdrawn".to_owned(),
        }
    }

    /// When it did not work, after "Could not " and before the reason.
    pub fn refused(self) -> &'static str {
        match self {
            Self::Leave => "leave",
            Self::Decline => "decline the invitation",
            Self::Withdraw => "withdraw the join request",
        }
    }

    /// When it did not work and there is no reason to give.
    pub fn broke_off(self) -> &'static str {
        match self {
            Self::Leave => "Could not leave the room.",
            Self::Decline => "Could not decline the invitation.",
            Self::Withdraw => "Could not withdraw the join request.",
        }
    }

    /// When the server did not answer, after "It is not known whether ".
    pub fn unsure(self) -> &'static str {
        match self {
            Self::Leave => "you left the room",
            Self::Decline => "you declined the invitation",
            Self::Withdraw => "you withdrew the join request",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The app goes by its room list and the worker by the SDK: both have the same words.
    #[test]
    fn an_invitation_is_declined_a_request_withdrawn_and_any_other_room_left() {
        use PreviewMembership::{Banned, Invited, Joined, Knocked, None as NotThere};
        for kind in RoomKind::SECTIONS {
            let (membership, way) = match kind {
                RoomKind::Invite => (Invited, WayOut::Decline),
                RoomKind::Knock => (Knocked, WayOut::Withdraw),
                RoomKind::Favourite | RoomKind::Person | RoomKind::Room | RoomKind::LowPriority => {
                    (Joined, WayOut::Leave)
                }
            };
            assert_eq!(WayOut::from(kind), way, "{kind:?}");
            assert_eq!(WayOut::from(membership), way, "{membership:?}");
        }
        // Out of it already, as from another device.
        for membership in [NotThere, Banned] {
            assert_eq!(WayOut::from(membership), WayOut::Leave);
        }
    }

    #[test]
    fn a_name_that_shows_nothing_is_none() {
        for (way, nameless) in [
            (WayOut::Leave, "Left the room"),
            (WayOut::Decline, "Invitation declined"),
            (WayOut::Withdraw, "Join request withdrawn"),
        ] {
            assert_eq!(way.worked(None), nameless);
            assert_eq!(way.worked(Some("\u{200b}")), nameless);
        }
    }
}
