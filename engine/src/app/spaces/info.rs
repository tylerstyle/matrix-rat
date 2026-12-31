//! The info of a space: a room's info (`Modal::RoomInfo`) with the rooms of the space in it. Enter
//! on one of them opens it, or shows what it is and the way in. Whoever may change the space takes
//! one out here (Del, and once more), or says that the space suggests it.

use crate::app::App;
use crate::manage::{Confirm, InfoPopup, InfoRow};
use crate::matrix::{ManageCmd, SpaceEdit};
use crate::modal::Modal;
use crate::palette::InfoBack;

/// When the space info has no right to show: the rights are the space's admins'.
const NOT_ALLOWED: &str = "You are not allowed to change the rooms of this space.";

impl App {
    /// Shows the info of the space `space_id` (`name` until the details are in).
    pub(in crate::app) fn open_space_info(
        &mut self,
        space_id: &str,
        name: &str,
        select: Option<InfoRow>,
    ) {
        if self.modal.is_some() || self.images.viewer_open() {
            return;
        }
        let name = match self.listed_space(space_id) {
            Some(space) => space.name.clone(),
            None if name.is_empty() => "Space".to_owned(),
            None => name.to_owned(),
        };
        let mut popup = InfoPopup::for_space(space_id, &name);
        let (in_space, can_add) = self.space_context(space_id);
        popup.set_space_context(in_space, can_add);
        if self.is_demo() {
            popup.set_details(self.demo_space_details(space_id, &name));
            popup.demo_access();
        }
        if let Some(row) = select {
            popup.select(row);
        }
        self.open_modal(Modal::RoomInfo(Box::new(popup)));
        self.manage(ManageCmd::Info {
            room_id: space_id.to_owned(),
        });
        self.ask_what_leaving_loses();
    }

    /// The info of the space the room list is narrowed to.
    pub(in crate::app) fn open_selected_space_info(&mut self) {
        match self.selected_space() {
            Some(space) => {
                let (id, name) = (space.id.clone(), space.name.clone());
                self.open_space_info(&id, &name, None);
            }
            None => self.show_toast("No space is selected"),
        }
    }

    /// Shows a room info once more: a space's, or that of a room still in the list.
    pub(in crate::app) fn reopen_info(&mut self, back: &InfoBack, select: Option<InfoRow>) {
        if back.space {
            return self.open_space_info(&back.room_id, "", select);
        }
        if let Some(index) = self.rooms.iter().position(|room| room.id == back.room_id) {
            self.open_info(Some(index), select);
        }
    }

    /// Enter on a room of the space: open it if we are in it, else what the room
    /// is, with the way in.
    pub(in crate::app) fn open_child(&mut self, row: InfoRow) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let Some(child) = info.child(row).cloned() else {
            return;
        };
        let joined = self.child_joined(&child);
        if joined && !child.space {
            if let Some(index) = self.rooms.iter().position(|room| room.id == child.room_id) {
                self.close_manage();
                self.open_joined_room_index(index);
                return;
            }
        } else if joined {
            // A space opens as what the room list is narrowed to; one deeper than
            // the list goes shows its info.
            self.close_manage();
            match self
                .spaces
                .iter()
                .position(|space| space.id == child.room_id)
            {
                Some(at) => self.select_space(Some(at)),
                None => self.open_space_info(&child.room_id, &child.name, None),
            }
            return;
        }
        self.open_room_preview(&child.room_id, child.via.clone());
    }

    /// Del (or the " remove " button) on a room of the space: asks first, takes it
    /// out on the second press.
    pub(in crate::app) fn remove_child(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.on_top.leaves_the_rows() {
            return;
        }
        info.error = None;
        info.notice = None;
        let Some(child) = info.selected_child().cloned() else {
            return;
        };
        // (Until the permissions are here, what may be done goes by the defaults.)
        if info
            .details
            .as_ref()
            .is_some_and(|it| it.permissions_pending)
        {
            return self.refuse(crate::manage::PERMISSIONS_NOT_YET);
        }
        if !info.can_edit_children() {
            return self.refuse(NOT_ALLOWED);
        }
        let space_id = info.room_id.clone();
        if !self.row_pressed(Confirm::RemoveChild(child.room_id.clone())) {
            return;
        }
        self.edit_space(space_id, child.room_id, SpaceEdit::Remove);
    }

    /// Space (or the " suggest " button) on a room of the space: suggested on or off. The
    /// window says so once the server has it ([`Self::on_space_edited`]).
    pub(in crate::app) fn toggle_child_suggested(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if info.busy.is_some() || !info.on_top.leaves_the_rows() {
            return;
        }
        info.error = None;
        info.notice = None;
        self.asking.withdraw();
        if !info.can_edit_children() {
            return self.refuse(NOT_ALLOWED);
        }
        let Some(InfoRow::Child(index)) = info.current() else {
            return;
        };
        let Some(child) = info.children().get(index) else {
            return;
        };
        let (child_id, on) = (child.room_id.clone(), !child.suggested);
        let space_id = info.room_id.clone();
        self.edit_space(space_id, child_id, SpaceEdit::Suggest(on));
    }

    /// "Remove from …" of a room's info, asked and answered: takes the room out of
    /// the space the room list is narrowed to.
    pub(in crate::app) fn remove_from_selected_space(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        let Some(space) = info.in_space.clone() else {
            return;
        };
        if !space.can_edit {
            info.error = Some(format!(
                "You are not allowed to take rooms out of {}.",
                space.name
            ));
            return;
        }
        let room_id = info.room_id.clone();
        self.edit_space(space.id, room_id, SpaceEdit::Remove);
    }
}

#[cfg(test)]
mod tests;
