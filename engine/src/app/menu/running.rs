//! Running the entry that was chosen ([`App::run_menu_at`]). Most entries are actions, done as
//! their key would do them, but about what the menu was opened for: the message is selected first,
//! and what is about a room is done for that room, whether it is the open one or not.

use crate::action::{Action, Pane};
use crate::app::App;
use crate::app::question::{About, Pressed};
use crate::manage::{Click, InfoRow};
use crate::matrix::MatrixCmd;
use crate::menu::{self, Run, Target};
use crate::modal::Modal;
use crate::model::ItemRef;

impl App {
    /// Runs the entry at `index` of the open menu. The menu closes first: what runs
    /// may open a popup of its own.
    pub(in crate::app) fn run_menu_at(&mut self, index: usize) {
        // Of an entry that asks first, the first Enter or click is only the question.
        if let Some(Modal::Menu(menu)) = &mut self.modal
            && let Some(run) = menu.asks_first(index)
        {
            menu.selected = index;
            if self.pressed(About::Entry(run)) != Pressed::Yes {
                return;
            }
        }
        let Some(Modal::Menu(menu)) = self.modal.take() else {
            return;
        };
        // A line that only says something: choosing it just closes the menu.
        let Some(run) = menu.run_at(index) else {
            return;
        };
        match menu.target {
            Target::Message(wanted) => {
                let Some(index) = self.find_message(&wanted) else {
                    self.show_toast("That message has changed or is gone");
                    return;
                };
                if !self.select_for_menu(index) {
                    return;
                }
                match run {
                    Run::Do(Action::React) => self.open_emoji_picker_for_message(index, None),
                    Run::Do(action) => self.perform(action),
                    Run::CopyPermalink => self.copy_permalink(index),
                    Run::CopyCode(block) => self.copy_code_block(index, block),
                    Run::ReadBy => {
                        let read_by = &self.messages()[index].read_by;
                        let items = menu::read_by_items(read_by);
                        let Some(target) = self.message_ref(index) else {
                            return;
                        };
                        self.show_menu(Target::Message(target), "Read by", items, menu.anchor);
                    }
                    Run::IgnoreUser => {
                        if let Some(user_id) = self.messages()[index].sender_id.clone() {
                            self.send_ignore_user(user_id, true);
                        }
                    }
                    Run::UnignoreUser => {
                        if let Some(user_id) = self.messages()[index].sender_id.clone() {
                            self.send_ignore_user(user_id, false);
                        }
                    }
                    Run::Report => self.open_report_modal(index),
                    Run::BanUser => self.open_ban_confirm_from_message(index),
                    Run::VotePoll => self.open_poll_vote(index),
                    Run::EndPoll => self.end_poll(index),
                    Run::OpenLink
                    | Run::CopyLink
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::ClearDraft
                    | Run::Paste => {}
                }
            }
            Target::Link { message, url } => {
                let found = self
                    .find_message(&message)
                    .and_then(|index| Some((index, self.find_link(index, &url)?)));
                let Some((index, link)) = found else {
                    self.show_toast("That link is no longer there");
                    return;
                };
                self.select_for_menu(index);
                match run {
                    Run::OpenLink => {
                        self.open_link(index, link);
                    }
                    Run::CopyLink => {
                        self.pending_copy = Some(url.into());
                        self.show_toast("Link copied");
                    }
                    Run::Do(_)
                    | Run::CopyPermalink
                    | Run::ReadBy
                    | Run::CopyCode(_)
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::ClearDraft
                    | Run::Paste
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
            Target::Room { id, kind } => {
                let Some((index, at)) = self.find_room(&id, kind) else {
                    self.show_toast("That room has changed or is no longer listed");
                    return;
                };
                match run {
                    Run::OpenRoom => self.perform(Action::OpenRoom(index)),
                    Run::MarkRead => {
                        self.mark_room_read(index);
                    }
                    Run::MarkUnread => {
                        self.mark_room_unread(index);
                    }
                    Run::Notifications => self.open_info(Some(index), Some(InfoRow::Notify)),
                    Run::Do(action) => self.perform_for_room(at, action),
                    Run::CopyPermalink
                    | Run::ReadBy
                    | Run::OpenLink
                    | Run::CopyLink
                    | Run::CopyCode(_)
                    | Run::ClearDraft
                    | Run::Paste
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
            Target::Space { id } => {
                if self.space != id {
                    self.show_toast("The room list now shows another space");
                    return;
                }
                if let Run::Do(action) = run {
                    self.perform(action);
                }
            }
            Target::Composer { room_id } => {
                if self.room_id().as_deref() != Some(room_id.as_str()) {
                    return;
                }
                self.set_focus(Pane::Composer);
                match run {
                    Run::Do(Action::React) => self.open_emoji_picker_for_message(index, None),
                    Run::Do(action) => self.perform(action),
                    Run::ClearDraft => {
                        self.clear_draft();
                    }
                    Run::Paste => {
                        self.request_clipboard_paste();
                    }
                    Run::CopyPermalink
                    | Run::ReadBy
                    | Run::OpenLink
                    | Run::CopyLink
                    | Run::CopyCode(_)
                    | Run::OpenRoom
                    | Run::MarkRead
                    | Run::MarkUnread
                    | Run::Notifications
                    | Run::IgnoreUser
                    | Run::UnignoreUser
                    | Run::Report
                    | Run::BanUser
                    | Run::VotePoll
                    | Run::EndPoll => {}
                }
            }
        }
    }

    /// Performs a room-level action for the room at place `at` of the room list.
    /// Those actions are about the room under the list's cursor, so the cursor is
    /// put there for the moment; focus and cursor are as before afterwards.
    ///
    /// Only for the actions named here. They open a popup or send a command and
    /// touch neither focus nor cursor; one that did (opening a room, say) would have
    /// its effect undone by the restoring below, so nothing else gets through.
    fn perform_for_room(&mut self, at: usize, action: Action) {
        if !matches!(
            action,
            Action::RoomInfo
                | Action::LeaveRoom
                | Action::OpenGallery
                | Action::OpenThreads
                | Action::ArchiveRoom
                | Action::CatchUp
                | Action::Manage(
                    Click::Favourite
                        | Click::LowPriority
                        | Click::AddToSpace
                        | Click::RemoveFromSpace
                )
        ) {
            debug_assert!(false, "not a room action of the menu: {action:?}");
            return;
        }
        let before = (self.focus, self.sidebar.cursor);
        self.focus = Pane::Sidebar;
        self.sidebar.cursor = at;
        self.perform(action);
        debug_assert_eq!((self.focus, self.sidebar.cursor), (Pane::Sidebar, at));
        (self.focus, self.sidebar.cursor) = before;
    }

    /// Tells the server that everything in that room has been read. The room need
    /// not be the open one. Returns `false` if refused while the live worker is down.
    pub(in crate::app) fn mark_room_read(&mut self, index: usize) -> bool {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; cannot mark as read right now");
            return false;
        }
        let public = self.read_receipts;
        // The worker takes the mark back along with the receipt.
        self.unmark_unread(index);
        self.no_unread_line_after_marking_read(index);
        let Some(room) = self.rooms.get_mut(index) else {
            return false;
        };
        // Shown at once; the next room list from the server has the last word.
        room.unread = 0;
        room.bold = false;
        room.mention = false;
        room.mentions = 0;
        if let Some(matrix) = &self.matrix {
            // About the room, also while one of its threads is open.
            matrix.send(MatrixCmd::MarkRead {
                room_id: room.id.clone(),
                public,
            });
        }
        true
    }

    fn copy_permalink(&mut self, index: usize) {
        let link = self.messages().get(index).and_then(|message| {
            let Some(ItemRef::Event(event)) = &message.item else {
                return None;
            };
            menu::permalink(&self.room_id()?, event, self.user_id.as_deref())
        });
        match link {
            Some(link) => {
                self.pending_copy = Some(link.into());
                self.show_toast("Link copied");
            }
            None => self.show_toast("This message has no link"),
        }
    }
}

#[cfg(test)]
mod tests;
