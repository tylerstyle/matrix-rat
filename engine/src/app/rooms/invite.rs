//! Inviting somebody to a room, and whether they may read what was written before: what is asked
//! about the room and the person while the window is open, and what is said once they were invited
//! or let in.
//!
//! The window itself is one of those in `new_room.rs`.

use crate::action::Action;
use crate::app::App;
use crate::manage::{NewPopup, Pending, Stage, invited_text, invited_without_text};
use crate::matrix::{Change, InviteFailed, ManageCmd, PAST_LOOK, PastMessages, PastShared};
use crate::modal::Modal;
use crate::time::Instant;

impl App {
    /// Asks what someone invited to the room of the open invitation could read of its past,
    /// if that is not known yet and no answer is on its way.
    pub(in crate::app) fn ask_past_messages(&mut self) {
        let room_id = match &self.modal {
            Some(Modal::New(popup))
                if popup.stage == Stage::Invite
                    && !popup.into_space
                    && popup.past.is_none()
                    // The worker looks no longer than this: after it, the answer was lost.
                    && popup.past_asked.is_none_or(|asked| asked.elapsed() >= PAST_LOOK) =>
            {
                popup.room.as_ref().map(|(room_id, _)| room_id.clone())
            }
            _ => None,
        };
        let Some(room_id) = room_id.filter(|_| self.worker_live()) else {
            return;
        };
        let request = self.next_request();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.past_request.get_or_insert(request);
            popup.past_asked = Some(Instant::now());
        }
        self.manage(ManageCmd::PastMessages { request, room_id });
    }

    /// Asks whether there is something to say about the person in the open invitation's
    /// field before they are sent the keys to past messages, if they could be and it was not
    /// asked yet. The invitation does not wait for the answer: the worker looks again.
    pub(in crate::app) fn check_person(&mut self) {
        let Some(Modal::New(popup)) = &self.modal else {
            return;
        };
        let (Some((room_id, _)), Some(user_id)) = (&popup.room, popup.person_to_check()) else {
            return;
        };
        let room_id = room_id.clone();
        if self.user_id.as_ref() == Some(&user_id) || !self.worker_live() {
            return;
        }
        let request = self.next_request();
        if let Some(Modal::New(popup)) = &mut self.modal {
            popup.check_asked(user_id.clone(), request);
        }
        self.manage(ManageCmd::CheckPerson {
            request,
            room_id,
            user_id,
        });
    }

    /// Someone was invited, or not: from the invitation's popup, or by accepting their
    /// request to join.
    pub(super) fn on_invited(
        &mut self,
        request: u64,
        room_id: &str,
        user_id: &str,
        change: Change,
        result: Result<PastShared, InviteFailed>,
    ) {
        let result = result.map_err(|failed| InviteFailed {
            text: failed.told(self.keymap.label_for(Action::RoomInfo)),
            look: false,
            ..failed
        });
        let accepted = change == Change::AcceptKnock;
        let done = match &result {
            Ok(past) => invited_text(accepted, *past),
            Err(_) => "",
        };
        /// What the room is called may take no more of a line than this.
        const ROOM_WIDTH: usize = 32;
        // Too much depends on these for a note that is gone after a moment. They are told
        // away from where the person and the room were named, so these come first.
        let to_be_read = match &result {
            Ok(PastShared::Changed) => Some(done),
            Err(failed) if failed.to_be_read => Some(failed.text.as_str()),
            Ok(_) | Err(_) => None,
        }
        .map(|text| match self.name_of(room_id) {
            Some(room) => {
                let room = crate::text::truncate(&crate::text::sanitize_line(&room), ROOM_WIDTH);
                format!("{user_id} · {room}: {text}")
            }
            None => format!("{user_id}: {text}"),
        });
        // The next request to join can be accepted before the answer about this one is in.
        // Put the outcome first so narrow status lines keep it visible beside a long user ID.
        let done = if accepted {
            format!("{done} · {user_id}")
        } else {
            done.to_owned()
        };
        // The popup that waits for this very invitation; one closed and opened again since is
        // about another, be it of the same person.
        if let Some(Modal::New(popup)) = &mut self.modal
            && popup.stage == Stage::Invite
            && popup.busy.is_some()
            && popup.request == Some(request)
        {
            match result {
                Ok(past) => {
                    let without = if past != PastShared::No {
                        None
                    } else if popup.share_offered() && popup.share_past {
                        Some(invited_without_text(accepted, true))
                    } else if popup.holds_past_back() {
                        Some(invited_without_text(accepted, false))
                    } else {
                        None
                    };
                    let shown = match without {
                        Some(text) if accepted => format!("{text} · {user_id}"),
                        Some(text) => text.to_owned(),
                        None => done,
                    };
                    self.modal = None;
                    match to_be_read {
                        Some(text) => self.open_note(&text),
                        None => self.show_toast(shown),
                    }
                }
                // It stays open, to correct a mistake or to invite without past messages.
                Err(failed) => {
                    popup.busy = None;
                    popup.request = None;
                    popup.error = Some(failed.text);
                    if let Some(doubt) = failed.doubt {
                        popup.set_doubt(user_id.to_owned(), doubt);
                    }
                    if failed.sharing && popup.share_offered() {
                        popup.focus = NewPopup::SHARE;
                    }
                }
            }
            return;
        }
        // The room's info, where this person was let in and nothing else since.
        let asked_here = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.answered(Pending::Accept(request)),
            _ => false,
        };
        // A request to join has no switch to turn off. So the invitation's popup takes over,
        // with the person filled in and the switch under the cursor.
        if asked_here
            && let Err(failed) = &result
            && failed.sharing
        {
            self.open_new_with(Stage::Invite, |popup| {
                popup.user.set(user_id);
                popup.join_request = Some(user_id.to_owned());
                popup.past = Some(PastMessages::Shareable);
                popup.focus = NewPopup::SHARE;
                popup.error = Some(failed.text.clone());
                if let Some(doubt) = &failed.doubt {
                    popup.set_doubt(user_id.to_owned(), doubt.clone());
                }
            });
            if matches!(self.modal, Some(Modal::New(_))) {
                return;
            }
        }
        match (to_be_read, result) {
            // In place of the room's info, which has a few lines for it and does not scroll.
            (Some(text), _) if asked_here => {
                self.close_manage();
                self.open_note(&text);
            }
            (Some(text), _) => self.tell_until_read(&text),
            (None, Ok(_)) => self.show_toast(done),
            (None, Err(failed)) if asked_here && matches!(self.modal, Some(Modal::RoomInfo(_))) => {
                self.setting_view_error(failed.text);
                // What was shown ahead of the answer is not true; look again.
                self.manage(ManageCmd::Info {
                    room_id: room_id.to_owned(),
                });
            }
            (None, Err(failed)) => self.show_toast(format!("{user_id}: {}", failed.text)),
        }
    }
}

#[cfg(test)]
mod tests;
