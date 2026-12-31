//! Spaces on `App`: a space is a room that holds other rooms and spaces. The room list can be
//! narrowed to one, its info shows the rooms in it, and rooms are put in and taken out.
//!
//! | File | Holds |
//! |---|---|
//! | `spaces/info.rs` | the info of a space: opening it, and what the rooms in it are for |
//! | `spaces/picker.rs` | picking a room to put into a space, or a space to put a room into |
//! | `spaces/changes.rs` | a change of what a space holds is sent, and its answer comes |
//! | `spaces/demo.rs` | the space of the demo, which has no server to ask |
//!
//! In here is what the room list knows of the spaces and where a room stands with them, how an open
//! info follows when they change, and that a space that was just made is selected.
//!
//! The state of the windows is in `crate::manage`, the worker's side in `matrix/spaces.rs`.

mod changes;
mod demo;
mod info;
mod picker;

use super::App;
use super::rooms::OPEN_WITHIN;
use crate::manage::{Pending, SpaceRef};
use crate::matrix::{SpaceChild, SpaceSummary};
use crate::modal::Modal;
use crate::time::Instant;

impl App {
    /// The space the room list is narrowed to.
    pub(super) fn selected_space(&self) -> Option<&SpaceSummary> {
        self.spaces.get(self.space_at?)
    }

    fn listed_space(&self, id: &str) -> Option<&SpaceSummary> {
        self.spaces.iter().find(|space| space.id == id)
    }

    /// The name of a space as the room list shows it, if it is listed.
    fn space_label(&self, id: &str) -> Option<String> {
        let at = self.spaces.iter().position(|space| space.id == id)?;
        self.space_display_name(at)
    }

    /// Whether we are in a room of a space: the room list knows the rooms, the
    /// spaces the list can be narrowed to, and the worker the deeper ones.
    pub(crate) fn child_joined(&self, child: &SpaceChild) -> bool {
        if child.space {
            self.listed_space(&child.room_id).is_some() || child.joined
        } else {
            self.rooms
                .iter()
                .any(|room| room.id == child.room_id && !room.is_pending())
        }
    }

    /// Where `room_id` stands with the spaces: the space the list is narrowed to if
    /// the room is directly in it, and whether some space of ours could take it.
    pub(super) fn space_context(&self, room_id: &str) -> (Option<SpaceRef>, bool) {
        let in_space = self
            .selected_space()
            .filter(|space| space.id != room_id && space.children.iter().any(|c| c == room_id))
            .map(|space| SpaceRef {
                id: space.id.clone(),
                // Safe to show wherever the room info and the menus put it.
                name: crate::text::sanitize_line(
                    &self.space_name().unwrap_or_else(|| space.name.clone()),
                ),
                can_edit: space.can_edit,
            });
        (in_space, !self.spaces_for(room_id).is_empty())
    }

    /// Keeps an open room info in step with the spaces. `listed`: whether the space
    /// it shows was in the list before this update; one that has left it closes. The
    /// list goes two levels deep only: a space that is still in a listed one has
    /// moved deeper, it was not left.
    pub(super) fn follow_spaces(&mut self, listed: bool) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let room_id = info.room_id.clone();
        let deeper = self
            .spaces
            .iter()
            .any(|space| space.children.contains(&room_id));
        if info.space
            && listed
            && !deeper
            && self.listed_space(&room_id).is_none()
            && info.pending != Some(Pending::Leave)
        {
            self.close_manage();
            self.show_toast("You are no longer in that space");
            return;
        }
        let (in_space, can_add) = self.space_context(&room_id);
        if let Some(Modal::RoomInfo(info)) = &mut self.modal {
            info.set_space_context(in_space, can_add);
        }
    }

    /// Selects the space that was just made, once the list has it.
    pub(super) fn select_pending_space(&mut self) {
        let Some((space_id, since)) = &self.manage.pending_space else {
            return;
        };
        if since.elapsed() > OPEN_WITHIN {
            self.manage.pending_space = None;
            return;
        }
        let Some(at) = self.spaces.iter().position(|space| space.id == *space_id) else {
            return;
        };
        self.manage.pending_space = None;
        self.select_space(Some(at));
    }

    /// The name of a room or space, from wherever it is known.
    pub(super) fn name_of(&self, id: &str) -> Option<String> {
        if let Some(room) = self.rooms.iter().find(|room| room.id == id) {
            return Some(room.name.clone());
        }
        if let Some(name) = self.space_label(id) {
            return Some(name);
        }
        match &self.modal {
            Some(Modal::RoomInfo(info)) if info.room_id == id => Some(info.name.clone()),
            Some(Modal::RoomInfo(info)) => info
                .children()
                .iter()
                .find(|child| child.room_id == id && !child.name.is_empty())
                .map(|child| child.name.clone()),
            _ => None,
        }
    }

    pub(super) fn on_space_created(&mut self, request: u64, result: Result<String, String>) {
        let asked = match &mut self.modal {
            Some(Modal::New(popup)) if popup.request == Some(request) => {
                popup.request = None;
                popup.busy = None;
                true
            }
            _ => false,
        };
        match (result, asked) {
            (Ok(space_id), true) => {
                self.close_manage();
                self.show_toast("Space created");
                self.manage.pending_space = Some((space_id, Instant::now()));
                self.select_pending_space();
            }
            (Ok(_), false) => self.show_toast("Done: the space is in your list of spaces"),
            (Err(error), true) => {
                if let Some(Modal::New(popup)) = &mut self.modal {
                    popup.error = Some(error);
                }
            }
            (Err(error), false) => self.show_toast(error),
        }
    }
}

#[cfg(test)]
mod tests;
