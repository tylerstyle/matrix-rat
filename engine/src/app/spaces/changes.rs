//! A change of what a space holds: put in, taken out, suggested or not. It is sent to the worker,
//! and an open info waits for the answer: it says what was done or what went wrong. Where no window
//! waits any more, a toast says it.

use crate::app::App;
use crate::manage::Pending;
use crate::matrix::{ManageCmd, SpaceEdit};
use crate::modal::Modal;

impl App {
    /// Sends a change of a space. An open room info is what asked: it waits for the
    /// answer. Without one, the answer comes as a toast.
    pub(super) fn edit_space(&mut self, space_id: String, child_id: String, edit: SpaceEdit) {
        if self.is_demo() {
            let result = self.demo_edit_space(&space_id, &child_id, edit);
            return self.space_edited(true, result);
        }
        if !self.worker_live() {
            self.show_toast("Not connected; cannot update space right now");
            return;
        }
        let request = self.next_request();
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.error = None;
            info.notice = None;
            let busy = match edit {
                SpaceEdit::Add => "Adding…",
                SpaceEdit::Remove => "Removing…",
                SpaceEdit::Suggest(_) => "Saving…",
            };
            info.wait_for(Pending::Space(request), busy);
            if let SpaceEdit::Suggest(_) = edit {
                info.suggested.insert(child_id.clone(), request);
            }
        }
        self.manage(ManageCmd::EditSpace {
            request,
            space_id,
            child_id,
            edit,
        });
    }

    pub(in crate::app) fn on_space_edited(
        &mut self,
        request: u64,
        space_id: &str,
        child_id: &str,
        edit: SpaceEdit,
        result: Result<(), String>,
    ) {
        // Only the view that asked takes the answer; any other just hears of it.
        let asked = match &mut self.modal {
            Some(Modal::RoomInfo(info)) => {
                // What the server took is so in any window on this space.
                if let SpaceEdit::Suggest(on) = edit
                    && info.room_id == space_id
                {
                    info.suggest(request, child_id, on, result.is_ok());
                }
                info.answered(Pending::Space(request))
            }
            _ => false,
        };
        let result = result.map(|()| self.space_edit_text(space_id, child_id, edit));
        self.space_edited(asked, result);
    }

    fn space_edited(&mut self, asked: bool, result: Result<String, String>) {
        let info = match &mut self.modal {
            Some(Modal::RoomInfo(info)) if asked => Some(info),
            _ => None,
        };
        match (result, info) {
            (Ok(done), Some(info)) => {
                info.notice = Some(done.clone());
                self.show_toast(done);
            }
            (Ok(done), None) => self.show_toast(done),
            (Err(error), Some(info)) => {
                info.error = Some(error);
                // The space may have changed since the window was opened; look again.
                let room_id = info.room_id.clone();
                self.manage(ManageCmd::Info { room_id });
            }
            (Err(error), None) => self.show_toast(error),
        }
    }

    /// "Added rust to Work" and the like.
    pub(super) fn space_edit_text(
        &self,
        space_id: &str,
        child_id: &str,
        edit: SpaceEdit,
    ) -> String {
        let room = self
            .name_of(child_id)
            .unwrap_or_else(|| "the room".to_owned());
        let space = self
            .name_of(space_id)
            .unwrap_or_else(|| "the space".to_owned());
        match edit {
            SpaceEdit::Add => format!("Added {room} to {space}"),
            SpaceEdit::Remove => format!("Took {room} out of {space}"),
            SpaceEdit::Suggest(true) => format!("{room} is suggested in {space}"),
            SpaceEdit::Suggest(false) => format!("{room} is no longer suggested in {space}"),
        }
    }
}

#[cfg(test)]
mod tests;
