//! The steps on a person, in the window that is about them: Room info, for whoever is
//! highlighted there, and user info. What can be done, what is asked and what is sent is decided
//! in [`crate::person`], the same for both; here is what was pressed, and whether that was the
//! answer to a question.

use super::App;
use super::question::{About, Pressed};
use crate::manage::{OTHER_ROLES, OnTop, Pending, RoleChooser};
use crate::modal::Modal;
use crate::people::UserPending;
use crate::person::{self, Doing, First, Own, Person, PersonStep};

#[cfg(test)]
mod tests;

/// The way out of a room, as it is called in these windows.
const LEAVE: &str = "“Leave”";

/// Whom something would be done to, and where.
struct Seat {
    room_id: String,
    person: Person,
    own: Own,
}

impl App {
    /// Whom `step` would be done to in the open window: `user_id`, for whom something was typed
    /// or chosen, or else whoever is highlighted. `None` where there is nobody for it, and while
    /// the window waits for an answer, a name is typed in it, or a page covers its rows.
    fn seat(&self, step: PersonStep, user_id: Option<&str>) -> Option<Seat> {
        match &self.modal {
            Some(Modal::RoomInfo(info)) if info.busy.is_none() && info.on_top.leaves_the_rows() => {
                Some(Seat {
                    room_id: info.room_id.clone(),
                    person: info.person(step, user_id)?,
                    own: info.own_rank(),
                })
            }
            Some(Modal::UserInfo(popup))
                if popup.busy.is_none() && user_id.is_none_or(|id| id == popup.user_id) =>
            {
                let is_self = self.user_info_ctx(&popup.user_id).is_self;
                Some(Seat {
                    // (Without a room there is only what is about our account.)
                    room_id: popup.room_id.clone().unwrap_or_default(),
                    person: popup.person(step, is_self)?,
                    own: popup.own_rank(),
                })
            }
            _ => None,
        }
    }

    /// A key, a button or a row for `step` was pressed: it is asked first, the reason or the
    /// role is chosen first, or the window says why it cannot be done.
    pub(super) fn person_pressed(&mut self, step: PersonStep) {
        let Some(seat) = self.seat(step, None) else {
            return;
        };
        self.forget_what_was_said();
        let first = match person::first(step, &seat.person, seat.own, LEAVE) {
            // Nobody answers a question, types a reason or chooses a role for nothing.
            Ok(_) if !self.worker_live() => Err(self.offline_or_demo_reason().to_owned()),
            first => first,
        };
        let first = match first {
            Ok(first) => first,
            Err(why) => {
                self.clear_subprompts();
                return self.refuse(why);
            }
        };
        match first {
            First::Asks(question, doing) => {
                if self.row_pressed(question) {
                    self.person_does(doing, seat, "");
                }
            }
            First::Reason(prompt) => self.open_on_top(OnTop::Reason(prompt)),
            First::Roles(chooser) => self.open_on_top(OnTop::Roles(chooser)),
            First::Does(doing) => {
                self.clear_subprompts();
                self.person_does(doing, seat, "");
            }
        }
    }

    /// Enter where the reason for a ban is typed, or the button beside it.
    pub(super) fn person_reason_given(&mut self) {
        let prompt = match &self.modal {
            Some(Modal::RoomInfo(info)) => info.on_top.reason().cloned(),
            Some(Modal::UserInfo(popup)) => popup.on_top.reason().cloned(),
            _ => None,
        };
        let Some(prompt) = prompt else {
            return;
        };
        let (step, doing) = match prompt.knock {
            true => (PersonStep::BanKnock, Doing::BanKnock),
            false => (PersonStep::Ban, Doing::Ban),
        };
        if let Some(seat) = self.still(step, &prompt.user_id) {
            self.clear_subprompts();
            self.person_does(doing, seat, prompt.reason.as_str());
        }
    }

    /// Whom something was typed or chosen for, if `step` can be done to them now. If not, the
    /// window says why, and what was typed or chosen stays.
    fn still(&mut self, step: PersonStep, user_id: &str) -> Option<Seat> {
        let seat = self.seat(step, Some(user_id))?;
        self.forget_what_was_said();
        let offline = || self.offline_or_demo_reason().to_owned();
        let why = person::refusal(step, &seat.person, LEAVE)
            .or_else(|| (!self.worker_live()).then(offline));
        match why {
            Some(why) => {
                self.refuse(why);
                None
            }
            None => Some(seat),
        }
    }

    /// A tap on a role in the list.
    pub(super) fn person_role_picked(&mut self, index: usize) {
        let picked = |chooser: &mut RoleChooser| chooser.select(index);
        if self.role_chooser().is_some_and(picked) {
            self.person_role_chosen();
        }
    }

    /// Enter in the list of roles, or a tap there.
    pub(super) fn person_role_chosen(&mut self) {
        let Some(chooser) = self.role_chooser() else {
            return;
        };
        let Some((level, _)) = chooser.chosen() else {
            return;
        };
        if level == chooser.current_level {
            return self.clear_subprompts();
        }
        let (user_id, asks) = (chooser.user_id.clone(), About::of_role(chooser));
        let Some(seat) = self.still(PersonStep::Role, &user_id) else {
            return;
        };
        // (The list follows what changes. Nobody is asked, and nothing is sent, for more than
        // can be given all the same.)
        if !RoleChooser::new(&seat.person, seat.own).offers(level) {
            self.clear_subprompts();
            return self.refuse(OTHER_ROLES);
        }
        if let Some(about) = asks
            && self.pressed(about) != Pressed::Yes
        {
            return;
        }
        self.clear_subprompts();
        self.person_does(Doing::Role(level), seat, "");
    }

    /// Sends what was decided about somebody, and has the window wait for the answer.
    fn person_does(&mut self, doing: Doing, seat: Seat, reason: &str) {
        let request = self.next_request();
        let (user_id, about) = (seat.person.user_id.clone(), seat.person.user_id);
        let (command, busy) = person::send(doing, request, seat.room_id, user_id, reason);
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => match doing {
                Doing::Accept => info.wait_for(Pending::Accept(request), busy),
                Doing::Ignore(ignore) => {
                    info.ignoring = Some(about);
                    info.wait_for(Pending::Ignore(ignore), busy);
                }
                Doing::Remove
                | Doing::Ban
                | Doing::BanKnock
                | Doing::Unban
                | Doing::Role(_)
                | Doing::Decline => info.wait_for(Pending::Step(request), busy),
            },
            Some(Modal::UserInfo(popup)) => {
                let pending = match doing {
                    Doing::Ignore(ignore) => UserPending::Ignore(ignore),
                    Doing::Remove
                    | Doing::Ban
                    | Doing::BanKnock
                    | Doing::Unban
                    | Doing::Role(_)
                    | Doing::Accept
                    | Doing::Decline => UserPending::Step(request),
                };
                popup.wait_for(pending, busy);
            }
            _ => return,
        }
        self.send_matrix(command);
    }

    /// Whether somebody is ignored now, or no longer: the window that waits for it says so.
    pub(super) fn person_ignored(
        &mut self,
        user_id: &str,
        ignored: bool,
        result: &Result<(), String>,
    ) {
        let (answered, error, notice) = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => (
                info.ignoring.as_deref() == Some(user_id)
                    && info.answered(Pending::Ignore(ignored)),
                &mut info.error,
                &mut info.notice,
            ),
            Some(Modal::UserInfo(popup)) => (
                popup.user_id == user_id && popup.answered(UserPending::Ignore(ignored)),
                &mut popup.error,
                &mut popup.notice,
            ),
            _ => return,
        };
        if !answered {
            return;
        }
        match result {
            Ok(()) => {
                *error = None;
                let now = match ignored {
                    true => "User ignored",
                    false => "Removed from ignored list",
                };
                *notice = Some(now.to_owned());
            }
            Err(why) => *error = Some(why.clone()),
        }
    }

    /// The open list of roles, where one can be chosen: nothing else is under way.
    fn role_chooser(&mut self) -> Option<&mut RoleChooser> {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) if info.busy.is_none() => info.on_top.roles_mut(),
            Some(Modal::UserInfo(popup)) if popup.busy.is_none() => popup.on_top.roles_mut(),
            _ => None,
        }
    }

    /// Opens the reason or the roles for the highlighted person, in place of what was open.
    fn open_on_top(&mut self, opens: OnTop) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.on_top = opens,
            Some(Modal::UserInfo(popup)) => popup.on_top = opens,
            _ => {}
        }
    }

    /// Something is pressed: what the window said of the last thing is no news any more.
    fn forget_what_was_said(&mut self) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => (info.error, info.notice) = (None, None),
            Some(Modal::UserInfo(popup)) => (popup.error, popup.notice) = (None, None),
            _ => {}
        }
    }
}
