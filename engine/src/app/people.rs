//! UI handlers and worker integration for User Info and Own Profile popups.
//!
//! | File | Holds |
//! |---|---|
//! | `answers.rs` | what the worker answers while user info is open |
//! | `rows.rs` | keys and clicks in user info, and what its rows do |
//! | `own_profile.rs` | the user's own name and picture, and the window for them |
//!
//! Here: opening user info, from a message, a list of members or a search. What the windows hold is
//! in `people.rs` beside `app/`, how they are drawn in `ui/people.rs`.

mod answers;
mod own_profile;
mod rows;

use super::App;
use crate::manage::InfoRow;
use crate::matrix::{MatrixCmd, RoomMember};
use crate::modal::Modal;
use crate::people::{UserAction, UserInfoCtx, UserInfoPopup, UserInfoRow};
use crate::text::{is_blank, sanitize_line};

pub(super) use own_profile::checked_display_name;

impl App {
    pub(super) fn next_user_info_request(&mut self) -> u64 {
        self.user_info_requests = self.user_info_requests.wrapping_add(1).max(1);
        self.user_info_requests
    }

    pub(crate) fn user_info_ctx(&self, user_id: &str) -> UserInfoCtx {
        UserInfoCtx {
            connected: !self.is_demo(),
            can_mention: self.room().is_some_and(|r| !r.is_pending()),
            is_self: self.user_id.as_deref() == Some(user_id),
            ignored: self.ignored_users.contains(user_id),
            own_replaced: self.own_replaced(),
            verify_refusal: self
                .verify
                .people_refusal(crate::time::Instant::now())
                .map(crate::verify::PeopleRefusal::short),
        }
    }

    /// Opens the User Info modal for `user_id`, fetching live profile details when connected.
    pub(super) fn open_user_info(
        &mut self,
        user_id: String,
        room_id: Option<String>,
        initial_name: Option<String>,
    ) {
        self.open_user_info_with(user_id, room_id, initial_name, None, false, 0, 0);
    }

    #[allow(clippy::too_many_arguments)]
    fn open_user_info_with(
        &mut self,
        user_id: String,
        room_id: Option<String>,
        initial_name: Option<String>,
        initial_member: Option<RoomMember>,
        own_is_creator: bool,
        own_power_level: i64,
        admin_count: usize,
    ) {
        let user_id = sanitize_line(user_id.trim());
        if user_id.is_empty() {
            return;
        }
        self.cancel_user_search();
        let initial_name = initial_name
            .map(|n| sanitize_line(&n))
            .filter(|n| !is_blank(n));
        let request = self.next_user_info_request();
        let connected = self.worker_live();
        let popup = UserInfoPopup::new(
            user_id.clone(),
            room_id.clone(),
            initial_name,
            initial_member,
            own_is_creator,
            own_power_level,
            admin_count,
            request,
            connected,
        );
        self.open_modal(Modal::UserInfo(Box::new(popup)));
        if connected {
            self.send_matrix(MatrixCmd::FetchUserProfile {
                request,
                user_id,
                room_id,
            });
        }
    }

    /// Opens User Info with the row of `action` selected and pressed once, as `Enter`
    /// would: what asks first there asks first here too.
    pub(super) fn open_user_info_at(
        &mut self,
        user_id: String,
        room_id: Option<String>,
        initial_name: Option<String>,
        action: UserAction,
    ) {
        self.open_user_info(user_id.clone(), room_id, initial_name);
        let ctx = self.user_info_ctx(&user_id);
        let Some(Modal::UserInfo(popup)) = &mut self.modal else {
            return;
        };
        let row = UserInfoRow::Action(action);
        if let Some(index) = popup.rows(&ctx).iter().position(|r| *r == row) {
            popup.select(index, &ctx);
            self.activate_user_info_row(row);
        }
    }

    /// Opens User Info for the sender of message `index` in the active timeline or thread.
    pub(super) fn open_user_info_from_sender(&mut self, index: usize) {
        let Some(msg) = self.messages().get(index) else {
            return;
        };
        let Some(user_id) = msg.sender_id.clone() else {
            self.show_toast("No user identity is available for this message");
            return;
        };
        let initial_name = (!is_blank(&msg.sender)).then(|| msg.sender.clone());
        let room_id = self.room_id();
        self.open_user_info(user_id, room_id, initial_name);
    }

    /// Opens User Info for the currently selected message's sender.
    pub(super) fn open_user_info_from_selection(&mut self) {
        let Some(index) = self.timeline.selected else {
            self.show_toast("Select a message first");
            return;
        };
        self.open_user_info_from_sender(index);
    }

    /// Opens User Info for a member row inside the Room Info popup.
    pub(super) fn open_user_info_from_room_member(&mut self, row: InfoRow) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let Some(mut member) = info.member(row).cloned() else {
            return;
        };
        if info.details.as_ref().is_some_and(|d| d.permissions_pending) {
            // What stands there goes by the defaults. User info looks for itself.
            member.removable = false;
            member.bannable = false;
            member.unbannable = false;
            member.role_editable = false;
        }
        let room_id = info.room_id.clone();
        let own_is_creator = info.details.as_ref().is_some_and(|d| d.own_is_creator);
        let own_power_level = info.details.as_ref().map_or(0, |d| d.own_power_level);
        let admin_count = info.details.as_ref().map_or(0, |d| d.admin_count);
        let initial_name = (!is_blank(&member.name)).then(|| member.name.clone());
        self.open_user_info_with(
            member.user_id.clone(),
            Some(room_id),
            initial_name,
            Some(member),
            own_is_creator,
            own_power_level,
            admin_count,
        );
    }

    /// Opens User Info for a user-search match in the New/Direct/Invite popup.
    pub(super) fn open_user_info_from_search(&mut self, index: usize) {
        let (picked, invite_room) = {
            let Some(Modal::New(popup)) = &self.modal else {
                return;
            };
            if popup.busy.is_some() {
                return;
            }
            if popup.message_written() {
                self.show_toast(super::begun::CHAT_BEGUN);
                return;
            }
            let Some(picked) = popup.user_results.get(index).cloned() else {
                return;
            };
            let room = popup.room.as_ref().map(|(id, _)| id.clone());
            (picked, room)
        };
        let room_id = invite_room.or_else(|| self.room_id());
        self.open_user_info(picked.user_id, room_id, picked.display_name);
    }
}

#[cfg(test)]
mod tests;
