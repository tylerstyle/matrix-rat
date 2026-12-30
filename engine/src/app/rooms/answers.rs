//! What the server answered about a room: each answer finds the window that asked, or says so in
//! a note if that is closed. Also opening a room as soon as the room list has it, and the texts
//! that wait until the user can read them.
//!
//! The answer to an invitation is in `invite.rs`.

use super::{CHAT_MADE, OPEN_WITHIN};
use crate::action::Pane;
use crate::app::App;
use crate::app::question::By;
use crate::manage::{Confirm, OnTop, Pending, SettingSubview, Stage, invited_text};
use crate::matrix::{Change, ManageCmd, ManageEvent, PastShared, PreviewMembership};
use crate::modal::{Modal, ToastPopup};
use crate::model::RoomKind;
use crate::time::Instant;

/// Said of a chat that was made, and that the room list does not have after [`OPEN_WITHIN`].
const CHAT_NOT_LISTED: &str =
    "The chat was made, but the room list does not have it yet. Look for it there in a while.";

/// How many windows wait at most to tell what became of something: an invitation, keys, a draft,
/// a change of a message. More than anybody has on its way at once.
pub(in crate::app) const TELL_LATER_MAX: usize = 16;

impl App {
    fn finish_open_or_knock(
        &mut self,
        request: u64,
        result: Result<String, String>,
        fallback_toast: &str,
        open_toast: Option<&str>,
    ) {
        // What the preview said: a space is not in the room list once we are in it.
        let space = matches!(
            &self.modal,
            Some(Modal::New(popup)) if popup.request == Some(request)
                && popup.preview.as_ref().is_some_and(|preview| preview.space)
        );
        // The first message goes on being typed until the chat opens (`open_made_chat`).
        let mut waits = false;
        let asked = match &mut self.modal {
            Some(Modal::New(popup)) if popup.request == Some(request) => {
                match &result {
                    Ok(room_id) if popup.takes_message() => {
                        popup.request = None;
                        popup.made = Some((room_id.clone(), Instant::now()));
                        waits = true;
                    }
                    Ok(_) | Err(_) => popup.stop_waiting(),
                }
                true
            }
            Some(Modal::RoomInfo(info)) => info.answered(Pending::Chat(request)),
            _ => false,
        };
        match (result, asked) {
            (Ok(_), true) if waits => self.open_pending_room(),
            (Ok(room_id), true) => {
                self.close_manage();
                if space {
                    // Joined, it is selected once the list of spaces has it; asked
                    // to join, it waits in the room list as a request does.
                    self.manage.pending_space = Some((room_id.clone(), Instant::now()));
                    self.select_pending_space();
                }
                self.manage.record_pending_open(room_id);
                self.open_pending_room();
                if let Some(toast) = open_toast {
                    self.show_toast(toast);
                }
            }
            (Ok(_), false) => self.show_toast(fallback_toast),
            (Err(error), true) => match &mut self.modal {
                Some(Modal::New(popup)) => popup.error = Some(error),
                Some(Modal::RoomInfo(info)) => info.error = Some(error),
                _ => {}
            },
            (Err(error), false) => self.show_toast(error),
        }
    }

    pub(in crate::app) fn on_manage(&mut self, event: ManageEvent) {
        match event {
            ManageEvent::Opened { request, result } => {
                if self.on_user_info_manage_opened(request, &result)
                    || self.on_followed(request, &result)
                    || self.on_upgraded(request, &result)
                {
                    return;
                }
                self.finish_open_or_knock(request, result, CHAT_MADE, None);
            }
            ManageEvent::Knocked { request, result } => {
                self.finish_open_or_knock(
                    request,
                    result,
                    "Join request sent",
                    Some("Join request sent"),
                );
            }
            ManageEvent::Preview { request, result } => {
                let mut membership_override = None;
                if let Ok(ref preview) = result
                    && preview.membership == PreviewMembership::None
                {
                    // A space we are in is among the spaces, not the rooms.
                    let space = self.spaces.iter().any(|space| space.id == preview.room_id);
                    membership_override = self
                        .rooms
                        .iter()
                        .find(|r| r.id == preview.room_id)
                        .map(|r| match r.kind {
                            RoomKind::Invite => PreviewMembership::Invited,
                            RoomKind::Knock => PreviewMembership::Knocked,
                            RoomKind::Favourite
                            | RoomKind::Person
                            | RoomKind::Room
                            | RoomKind::LowPriority => PreviewMembership::Joined,
                        })
                        .or(space.then_some(PreviewMembership::Joined));
                }
                if let Some(Modal::New(popup)) = &mut self.modal
                    && popup.stage == Stage::Preview
                    && popup.preview_request == Some(request)
                {
                    popup.preview_loading = false;
                    popup.preview_request = None;
                    match result {
                        Ok(mut preview) => {
                            if let Some(m) = membership_override {
                                preview.membership = m;
                            }
                            popup.preview = Some(*preview);
                            popup.error = None;
                            popup.focus = popup.default_preview_focus();
                        }
                        Err(error) => {
                            popup.preview = None;
                            popup.error = Some(error);
                            popup.focus = popup.default_preview_focus();
                        }
                    }
                }
            }
            ManageEvent::NoDirectChat { request, user_id } => {
                if self.on_user_info_no_direct_chat(request, &user_id) {
                    return;
                }
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.answered(Pending::Chat(request))
                {
                    // The question belongs to that person's row, wherever the
                    // selection went meanwhile. Gone from the list: nothing to ask.
                    let row = info.rows().into_iter().find(
                        |row| matches!(info.member(*row), Some(member) if member.user_id == user_id),
                    );
                    if let Some(row) = row {
                        info.select(row);
                        self.row_asks(Confirm::NewChat(user_id), By::Itself);
                    }
                }
            }
            ManageEvent::Left {
                room_id,
                way,
                result,
            } => {
                let shown = match &mut self.modal {
                    Some(Modal::RoomInfo(info)) if info.room_id == room_id => {
                        info.answered(Pending::Leave);
                        true
                    }
                    _ => false,
                };
                match result {
                    Ok(()) => {
                        // The room list may have dropped the room already.
                        let name = match &self.modal {
                            Some(Modal::RoomInfo(info)) if shown => Some(info.name.clone()),
                            _ => self
                                .rooms
                                .iter()
                                .find(|room| room.id == room_id)
                                .map(|room| room.name.clone()),
                        };
                        if shown {
                            self.close_manage();
                        }
                        self.show_toast(way.worked(name.as_deref()));
                    }
                    Err(error) => match &mut self.modal {
                        Some(Modal::RoomInfo(info)) if shown => info.error = Some(error),
                        _ => self.show_toast(error),
                    },
                }
            }
            ManageEvent::Done {
                room_id,
                change,
                result,
            } => self.on_change_done(&room_id, change, Pending::Change(change), result),
            ManageEvent::StepDone {
                request,
                room_id,
                change,
                result,
            } => self.on_change_done(&room_id, change, Pending::Step(request), result),
            ManageEvent::SpaceCreated { request, result } => {
                self.on_space_created(request, result);
            }
            ManageEvent::SpaceEdited {
                request,
                space_id,
                child_id,
                edit,
                result,
            } => self.on_space_edited(request, &space_id, &child_id, edit, result),
            ManageEvent::PastMessages { request, past } => {
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.answer_past(request, past);
                }
                // The field may have been filled in from the start.
                self.check_person();
            }
            ManageEvent::PersonChecked { request, doubt } => {
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.answer_check(request, doubt);
                }
            }
            ManageEvent::Invited {
                request,
                room_id,
                user_id,
                change,
                result,
            } => self.on_invited(request, &room_id, &user_id, change, result),
            ManageEvent::Gone { room_id } => self.info_gone(&room_id),
            ManageEvent::Access {
                request,
                room_id,
                listed,
                guests,
            } => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    info.answer_access(request, listed, guests);
                }
            }
            ManageEvent::Info { room_id, result } => {
                if let Some(Modal::RoomInfo(info)) = &mut self.modal
                    && info.room_id == room_id
                {
                    match result {
                        Ok(details) => info.set_details(*details),
                        // What is shown stays, with the reason it may be out of date.
                        Err(error) => info.error = Some(error),
                    }
                }
            }
        }
    }

    /// No window, viewer or help page is in the way of another one.
    fn nothing_open(&self) -> bool {
        self.modal.is_none() && !self.help_open && !self.images.viewer_open() && !self.video_open()
    }

    /// Opens a window with `text` that stays until it is closed, in place of the one that is
    /// open.
    pub(super) fn open_note(&mut self, text: &str) {
        self.composer.set_selection(None);
        // It names a person, by what a server calls them.
        let text = crate::text::sanitize_line(text);
        self.bump_modal_gen();
        self.modal = Some(Modal::Toast(ToastPopup::unasked(text)));
        self.dirty = true;
    }

    /// Something that has to be read waits, and could be read now: the status line says so, and
    /// opens it ([`crate::action::Action::ReadNotice`]).
    pub(crate) fn notice_waits(&self) -> bool {
        !self.tell_later.is_empty() && self.nothing_open()
    }

    /// The user wants to read what waits, whatever is typed: that stays where it is.
    pub(in crate::app) fn read_notice(&mut self) {
        if self.nothing_open()
            && let Some(text) = self.tell_later.pop_front()
        {
            self.open_modal(Modal::Toast(ToastPopup::new(text)));
        }
    }

    /// [`Self::open_note`] at the next moment that suits. Over something that is typed the
    /// window would take the next keys, and while another one is open, its place: so this is a
    /// toast then, the status line announces it, and the window comes after it.
    pub(in crate::app) fn tell_until_read(&mut self, text: &str) {
        if self.nothing_open() && !self.verify.typing() && !self.something_typed() {
            self.open_note(text);
            return;
        }
        let text = crate::text::sanitize_line(text);
        self.show_toast(text.as_str());
        if !self.tell_later.contains(&text) {
            self.tell_later.push_back(text);
        }
        // Each is the answer to something the user did, or comes once a session: there are no
        // more than a few.
        if self.tell_later.len() > TELL_LATER_MAX {
            self.tell_later.pop_front();
        }
    }

    /// One after the other, each in a window of its own.
    pub(in crate::app) fn tell_later_tick(&mut self) {
        if !self.tell_later.is_empty()
            && !self.verify.typing()
            && !self.something_typed()
            && self.nothing_open()
            && let Some(text) = self.tell_later.pop_front()
        {
            self.open_note(&text);
        }
    }

    /// `answer` ends the wait for it, in the window that has one.
    pub(in crate::app) fn on_change_done(
        &mut self,
        room_id: &str,
        change: Change,
        answer: Pending,
        result: Result<(), String>,
    ) {
        let done = match change {
            // This and accepting a request to join are told by `on_invited`.
            Change::Invite => invited_text(false, PastShared::No),
            Change::Kick => "Removed from the room",
            Change::Ban => "Banned from the room",
            Change::Unban => "Unbanned",
            Change::SetRole => "Role updated",
            Change::AcceptKnock => invited_text(true, PastShared::No),
            Change::DeclineKnock => "Join request declined",
            Change::BanKnock => "Declined and banned",
            Change::Name => "Room renamed",
            Change::OwnName => "Name in room updated",
            Change::Topic => "Topic changed",
            Change::Favourite(true) => "Added to favourites",
            Change::Favourite(false) => "Removed from favourites",
            Change::LowPriority(true) => "Marked low priority",
            Change::LowPriority(false) => "Removed from low priority",
            Change::Notify => "",
            Change::JoinRule => "Who can join updated",
            Change::GuestAccess(_) => "Guest access updated",
            Change::Listed(true) => "Listed in the public directory",
            Change::Listed(false) => "Taken off the public directory",
            Change::HistoryVisibility => "History visibility updated",
            Change::EnableEncryption => "Encryption turned on",
            Change::RoomAvatar => "Room picture updated",
            Change::RemoveRoomAvatar => "Room picture removed",
            Change::Addresses => "Room addresses updated",
            Change::CreateLocalAlias => "Local address created",
            Change::DeleteLocalAlias => "Local address deleted",
            Change::Direct(true) => "Marked as a direct chat",
            Change::Direct(false) => "Unmarked as a direct chat",
            Change::Permissions => "Permissions updated",
        };
        self.change_done(room_id, change, answer, done, result);
    }

    /// The answer to a change, with `done` to say when it was made.
    fn change_done(
        &mut self,
        room_id: &str,
        change: Change,
        answer: Pending,
        done: &'static str,
        result: Result<(), String>,
    ) {
        if self.on_user_info_step_done(answer, done, &result) {
            return;
        }
        match &mut self.modal {
            // The change this view is waiting for; any other answer is not its own.
            Some(Modal::RoomInfo(info))
                if info.room_id == room_id && info.pending == Some(answer) =>
            {
                info.answered(answer);
                match result {
                    Ok(()) => {
                        // No sync tells of these: the server's yes is the news.
                        if let Change::GuestAccess(access) = change {
                            info.guests.set(Ok(access));
                        } else if let Change::Listed(listed) = change {
                            info.listed.set(Ok(listed));
                        }
                        match change {
                            Change::Addresses
                            | Change::CreateLocalAlias
                            | Change::DeleteLocalAlias => {
                                if let Some(SettingSubview::Addresses {
                                    input,
                                    error,
                                    notice,
                                    ..
                                }) = info.on_top.page_mut()
                                {
                                    if change != Change::DeleteLocalAlias {
                                        input.clear();
                                    }
                                    *error = None;
                                    *notice = (!done.is_empty()).then(|| done.to_owned());
                                }
                            }
                            Change::JoinRule
                            | Change::GuestAccess(_)
                            | Change::Listed(_)
                            | Change::HistoryVisibility
                            | Change::EnableEncryption
                            | Change::RoomAvatar
                            | Change::RemoveRoomAvatar
                            | Change::Permissions => {
                                info.on_top = OnTop::Nothing;
                                if !done.is_empty() {
                                    info.notice = Some(done.to_owned());
                                }
                            }
                            Change::Direct(_) if !done.is_empty() => {
                                info.notice = Some(done.to_owned());
                            }
                            Change::Invite
                            | Change::Kick
                            | Change::Ban
                            | Change::Unban
                            | Change::SetRole
                            | Change::AcceptKnock
                            | Change::DeclineKnock
                            | Change::BanKnock
                            | Change::Name
                            | Change::OwnName
                            | Change::Topic
                            | Change::Favourite(_)
                            | Change::LowPriority(_)
                            | Change::Notify
                            | Change::Direct(_) => {}
                        }
                        if !done.is_empty() {
                            self.show_toast(done);
                        }
                    }
                    Err(error) => {
                        // Asked again, the server would say no again, at more length than
                        // the confirmation has room for: the info shows it.
                        if matches!(change, Change::Listed(_)) {
                            info.on_top = OnTop::Nothing;
                        }
                        self.setting_view_error(error);
                        // What was shown ahead of the answer is not true; look again.
                        let room_id = room_id.to_owned();
                        self.manage(ManageCmd::Info { room_id });
                        // Without an answer the change may have been made all the same.
                        if matches!(change, Change::Listed(_) | Change::GuestAccess(_)) {
                            self.ask_access();
                        }
                    }
                }
            }
            _ => match result {
                Ok(()) if !done.is_empty() => self.show_toast(done),
                Ok(()) => {}
                Err(error) => self.show_toast(error),
            },
        }
    }

    /// Keeps the room popups in step with the room list: an accepted invitation shows
    /// what a room offers, a room that is gone takes its popup with it.
    fn follow_room_list(&mut self) {
        let (room_id, leaving) = match &self.modal {
            // A space is not in the room list; `follow_spaces` keeps its info.
            Some(Modal::RoomInfo(info)) if info.space => return,
            Some(Modal::RoomInfo(info)) => {
                (info.room_id.clone(), info.pending == Some(Pending::Leave))
            }
            // Spaces are not in the room list.
            Some(Modal::New(popup)) if popup.stage == Stage::Invite && popup.into_space => return,
            Some(Modal::New(popup)) if popup.stage == Stage::Invite => match &popup.room {
                Some((id, _)) => (id.clone(), false),
                None => return,
            },
            _ => return,
        };
        let listed = self
            .rooms
            .iter()
            .find(|room| room.id == room_id)
            .map(|room| (room.kind, room.name.clone()));
        match (listed, &mut self.modal) {
            (Some((kind, name)), Some(Modal::RoomInfo(info))) => {
                if info.details.is_none() {
                    info.name = name;
                }
                let was_pending = info.pending();
                info.set_kind(kind);
                if was_pending && !info.pending() {
                    self.ask_what_leaving_loses();
                }
            }
            (Some(_), _) => {}
            // Our own leaving closes the view when its answer is there.
            (None, _) if leaving => {}
            (None, _) => {
                self.close_manage();
                self.show_toast("You are no longer in that room");
            }
        }
    }

    /// The worker says that we are no longer in the room whose info is open: the info
    /// closes, as when the room leaves the room list. Our own leaving closes it when
    /// its answer is there.
    fn info_gone(&mut self, room_id: &str) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        if info.room_id != room_id || info.pending == Some(Pending::Leave) {
            return;
        }
        let what = if info.space { "space" } else { "room" };
        self.close_manage();
        self.show_toast(format!("You are no longer in that {what}"));
    }

    /// Opens the room that was just joined or created, once the room list has it.
    /// Called when the answer arrives and after every update of the list.
    ///
    /// The chat that a "New chat" window waits for is another matter than a room that was
    /// asked for before it (an old room's new one, say): that one opens behind the window.
    /// Listed together, only the chat opens. The other one, opened first and left at once,
    /// would count as read, and as a room that the user was in.
    pub(in crate::app) fn open_pending_room(&mut self) {
        self.follow_room_list();
        self.open_made_chat();
        self.open_asked_room();
    }

    /// The room asked for last, but for the chat of a window that waits.
    fn open_asked_room(&mut self) {
        let Some((room_id, since)) = &self.manage.pending_open else {
            return;
        };
        if since.elapsed() > OPEN_WITHIN {
            self.manage.pending_open = None;
            return;
        }
        let Some(index) = self.rooms.iter().position(|room| room.id == *room_id) else {
            return;
        };
        self.manage.pending_open = None;
        self.open_listed_room(index);
    }

    /// The chat that the "New chat" window waits for opens in place of the window, and what
    /// was typed there goes along into this chat and no other.
    fn open_made_chat(&mut self) {
        let Some(Modal::New(popup)) = &mut self.modal else {
            return;
        };
        let Some((room_id, _)) = &popup.made else {
            return;
        };
        let Some(index) = self.rooms.iter().position(|room| room.id == *room_id) else {
            return;
        };
        let cursor = popup.message.cursor();
        let text = popup.message.take_string();
        let going = self.keys_are_here();
        self.close_manage();
        // Here the user goes on writing: a room asked for before does not take its place.
        self.manage.pending_open = None;
        self.open_listed_room(index);
        // What is typed next is for the message box, wherever the keys were behind the window.
        self.set_focus(Pane::Composer);
        if self.go_on_in_chat(&text, cursor) && going {
            self.keys_go_along();
        }
    }

    fn open_listed_room(&mut self, index: usize) {
        if Some(index) != self.open_index() || self.thread_open() {
            self.open_room(index);
        }
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
    }

    /// The chat that was made has not come into the room list for so long that it does not
    /// open by itself any more: its window says so, and keeps what was typed.
    pub(in crate::app) fn made_chat_tick(&mut self) {
        if let Some(Modal::New(popup)) = &mut self.modal
            && let Some((_, since)) = &popup.made
            && since.elapsed() > OPEN_WITHIN
        {
            popup.stop_waiting();
            popup.error = Some(CHAT_NOT_LISTED.to_owned());
            self.dirty = true;
        }
    }
}

#[cfg(test)]
mod tests;
