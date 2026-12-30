//! What the worker answers while user info is open: who the person is, the direct chat that was
//! asked for, and what came of a step on them. An answer to an older question changes nothing.

use crate::app::App;
use crate::app::question::By;
use crate::manage::{Confirm, Pending};
use crate::matrix::{MatrixCmd, Membership, UserProfile};
use crate::modal::Modal;
use crate::people::{UserAction, UserInfoRow, UserPending};

impl App {
    /// Applies fetched profile data to the matching open User Info modal.
    pub(in crate::app) fn on_user_profile(
        &mut self,
        request: u64,
        result: Result<UserProfile, String>,
    ) {
        let ctx_uid = match &self.modal {
            Some(Modal::UserInfo(popup)) if popup.request == request => popup.user_id.clone(),
            _ => return,
        };
        let ctx = self.user_info_ctx(&ctx_uid);
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        popup.loading = false;
        match result {
            Ok(profile) => {
                let why = popup.not_loaded.take();
                if why.is_some() && popup.error == why {
                    popup.error = None;
                }
                // (Where they could not be looked up, neither were we.)
                if profile.room_member != Membership::Unknown {
                    popup.own_is_creator = profile.own_is_creator;
                    popup.own_power_level = profile.own_power_level;
                    popup.admin_count = profile.admin_count;
                }
                if popup.error.is_none()
                    && popup.notice.is_none()
                    && let Some(note) = &profile.note
                {
                    popup.notice = Some(note.clone());
                }
                let prev_row = popup.current(&ctx);
                popup.profile = Some(profile);
                let rows = popup.rows(&ctx);
                if let Some(prev) = prev_row
                    && let Some(idx) = rows.iter().position(|r| *r == prev)
                {
                    popup.selected = idx;
                } else {
                    popup.selected = popup.selected.min(rows.len().saturating_sub(1));
                }
                popup.follow_them();
            }
            Err(err) => {
                popup.not_loaded = Some(err.clone());
                popup.error = Some(err);
            }
        }
        // The permissions may have come while the answer was on its way: it does not know of
        // them, and they do not come again. Once, whatever the next answer says.
        let known = self.rooms.iter().any(|room| {
            Some(room.id.as_str()) == popup.room_id.as_deref() && room.power.levels_known
        });
        if known && popup.permissions_pending() && !popup.overtaken {
            popup.overtaken = true;
            let (user_id, room_id) = (popup.user_id.clone(), popup.room_id.clone());
            self.ask_user_info_again(user_id, room_id);
        }
    }

    pub(in crate::app) fn on_user_info_manage_opened(
        &mut self,
        request: u64,
        result: &Result<String, String>,
    ) -> bool {
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return false;
        };
        if !popup.answered(UserPending::Chat(request)) {
            return false;
        }
        match result {
            Ok(room_id) => {
                self.modal = None;
                self.manage.record_pending_open(room_id.clone());
                self.open_pending_room();
            }
            Err(err) => popup.error = Some(err.clone()),
        }
        true
    }

    pub(in crate::app) fn on_user_info_no_direct_chat(
        &mut self,
        request: u64,
        user_id: &str,
    ) -> bool {
        let ctx = self.user_info_ctx(user_id);
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return false;
        };
        if !popup.answered(UserPending::Chat(request)) {
            return false;
        }
        if let Some(idx) = popup
            .rows(&ctx)
            .iter()
            .position(|r| *r == UserInfoRow::Action(UserAction::DirectChat))
        {
            popup.select(idx, &ctx);
            self.row_asks(Confirm::NewChat(user_id.to_owned()), By::Itself);
        }
        true
    }

    pub(in crate::app) fn on_user_info_step_done(
        &mut self,
        answer: Pending,
        done_msg: &str,
        result: &Result<(), String>,
    ) -> bool {
        let Pending::Step(request) = answer else {
            return false;
        };
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return false;
        };
        if !popup.answered(UserPending::Step(request)) {
            return false;
        }
        match result {
            Ok(()) => {
                popup.error = None;
                if !done_msg.is_empty() {
                    popup.notice = Some(done_msg.to_owned());
                }
            }
            Err(err) => popup.error = Some(err.clone()),
        }
        // (Also after a no: something is other than the window has it.)
        let (user_id, room_id) = (popup.user_id.clone(), popup.room_id.clone());
        self.ask_user_info_again(user_id, room_id);
        true
    }

    /// The power levels of a room are here: who was looked up without them is looked up again.
    pub(in crate::app) fn on_permissions_arrived(&mut self, room_id: &str) {
        if let Some(Modal::UserInfo(popup)) = &self.modal
            && popup.room_id.as_deref() == Some(room_id)
            && popup.permissions_pending()
        {
            let user_id = popup.user_id.clone();
            self.ask_user_info_again(user_id, Some(room_id.to_owned()));
        }
    }

    /// The open details are out of date: what they show stays until the answer.
    pub(in crate::app) fn ask_user_info_again(&mut self, user_id: String, room_id: Option<String>) {
        if !self.worker_live() {
            return;
        }
        let request = self.next_user_info_request();
        if let Some(Modal::UserInfo(popup)) = &mut self.modal {
            popup.request = request;
        }
        self.send_matrix(MatrixCmd::FetchUserProfile {
            request,
            user_id,
            room_id,
        });
    }
}
