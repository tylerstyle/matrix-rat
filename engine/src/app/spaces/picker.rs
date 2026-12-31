//! Picking what goes into what: a room for a space, or a space for a room. Both are picked in the
//! palette, from the app's own lists ([`Pick`]). What the space holds already is left out, and so
//! are, for a room, the spaces that the user may not change. Where the palette was opened from an
//! info, that is shown again afterwards.
//!
//! [`App::picked`] takes what was picked, also the room that a message is forwarded to.

use crate::app::App;
use crate::manage::InfoRow;
use crate::matrix::SpaceEdit;
use crate::modal::Modal;
use crate::palette::{Category, InfoBack, Palette, Pick, PickItem};

impl App {
    /// The spaces `room_id` could be put into: ours to change, not the room itself,
    /// not holding it already. Each once, named as the room list names it.
    pub(super) fn spaces_for(&self, room_id: &str) -> Vec<PickItem> {
        let mut items: Vec<PickItem> = Vec::new();
        for (at, space) in self.spaces.iter().enumerate() {
            if !space.can_edit
                || space.id == room_id
                || space.children.iter().any(|child| child == room_id)
                || items.iter().any(|item| item.id == space.id)
            {
                continue;
            }
            items.push(PickItem {
                id: space.id.clone(),
                name: self
                    .space_display_name(at)
                    .unwrap_or_else(|| space.name.clone()),
                hint: None,
                category: Category::Space,
            });
        }
        items
    }

    /// What could be put into the space `space_id`: the rooms we are in and our other
    /// spaces, leaving out what it holds already.
    fn rooms_for(&self, space_id: &str, held: &[String]) -> Vec<PickItem> {
        let free = |id: &str| id != space_id && !held.iter().any(|child| child == id);
        let mut items: Vec<PickItem> = crate::model::RoomKind::SECTIONS
            .iter()
            .flat_map(|kind| self.rooms.iter().filter(move |room| room.kind == *kind))
            .filter(|room| !room.is_pending() && free(&room.id))
            .map(|room| PickItem {
                id: room.id.clone(),
                name: room.name.clone(),
                hint: None,
                category: Category::Room,
            })
            .collect();
        for (at, space) in self.spaces.iter().enumerate() {
            if free(&space.id) && !items.iter().any(|item| item.id == space.id) {
                items.push(PickItem {
                    id: space.id.clone(),
                    name: self
                        .space_display_name(at)
                        .unwrap_or_else(|| space.name.clone()),
                    hint: None,
                    category: Category::Space,
                });
            }
        }
        items
    }

    /// "Add a room…" of the space info: pick one of the rooms we are in.
    pub(in crate::app) fn add_child_from_info(&mut self) {
        let Some(Modal::RoomInfo(info)) = &mut self.modal else {
            return;
        };
        if !info.can_edit_children() {
            info.error = Some("You are not allowed to add rooms to this space.".to_owned());
            return;
        }
        let held: Vec<String> = info
            .children()
            .iter()
            .map(|child| child.room_id.clone())
            .collect();
        let (space_id, space_name) = (info.room_id.clone(), info.name.clone());
        self.open_room_picker(space_id, space_name, &held, true);
    }

    /// The rooms that could be put into the space `space_id`, to pick one. `back`:
    /// the space's info was open and is shown again afterwards.
    fn open_room_picker(
        &mut self,
        space_id: String,
        space_name: String,
        held: &[String],
        back: bool,
    ) {
        let items = self.rooms_for(&space_id, held);
        if items.is_empty() {
            return self.tell("Every room you are in is in this space already.");
        }
        if back {
            self.close_manage();
        }
        if self.modal.is_some() || self.images.viewer_open() {
            return;
        }
        let pick = Pick::IntoSpace {
            back: back.then(|| InfoBack {
                room_id: space_id.clone(),
                space: true,
            }),
            space_id,
            space_name,
        };
        self.open_modal(Modal::Palette(Palette::open_pick(&items, pick)));
    }

    /// The spaces the room `room_id` could be put into, to pick one. `back`: the room
    /// info to show again afterwards.
    fn open_space_picker(&mut self, room_id: String, room_name: String, back: Option<InfoBack>) {
        let items = self.spaces_for(&room_id);
        if items.is_empty() {
            return self.tell(if self.spaces.is_empty() {
                "You are not in any space."
            } else {
                "None of your spaces that you may change can take this room."
            });
        }
        if back.is_some() {
            self.close_manage();
        }
        if self.modal.is_some() || self.images.viewer_open() {
            return;
        }
        let pick = Pick::ToSpace {
            back,
            room_id,
            room_name,
        };
        self.open_modal(Modal::Palette(Palette::open_pick(&items, pick)));
    }

    /// "Add to a space…" for the room the room-level commands are about.
    pub(in crate::app) fn add_target_room_to_space(&mut self) {
        let Some(room) = self.target_room().and_then(|index| self.rooms.get(index)) else {
            self.show_toast("No room is open");
            return;
        };
        if room.is_pending() {
            self.show_toast(room.kind.pending_hint());
            return;
        }
        let (room_id, name) = (room.id.clone(), room.name.clone());
        self.open_space_picker(room_id, name, None);
    }

    /// "Add to a space…" in a room's info.
    pub(in crate::app) fn add_to_space_from_info(&mut self) {
        let Some(Modal::RoomInfo(info)) = &self.modal else {
            return;
        };
        let back = InfoBack {
            room_id: info.room_id.clone(),
            space: info.space,
        };
        let (room_id, name) = (info.room_id.clone(), info.name.clone());
        self.open_space_picker(room_id, name, Some(back));
    }

    /// "Add a room…" for the space the room list is narrowed to.
    pub(in crate::app) fn add_room_to_selected_space(&mut self) {
        let Some(space) = self.selected_space() else {
            self.show_toast("No space is selected");
            return;
        };
        if !space.can_edit {
            self.show_toast("You are not allowed to add rooms to this space");
            return;
        }
        let (space_id, held) = (space.id.clone(), space.children.clone());
        let name = self.space_name().unwrap_or_else(|| space.name.clone());
        self.open_room_picker(space_id, name, &held, false);
    }

    /// A room (or space) was picked in the palette.
    pub(in crate::app) fn picked(&mut self, pick: Pick, picked: String) {
        match pick {
            Pick::Forward(target) => self.forward_to_room(target, picked),
            Pick::IntoSpace { space_id, back, .. } => {
                if let Some(back) = back {
                    self.reopen_info(&back, Some(InfoRow::AddChild));
                }
                self.edit_space(space_id, picked, SpaceEdit::Add);
            }
            Pick::ToSpace { room_id, back, .. } => {
                if let Some(back) = back {
                    self.reopen_info(&back, Some(InfoRow::AddToSpace));
                }
                self.edit_space(picked, room_id, SpaceEdit::Add);
            }
        }
    }

    /// Says something in the open room info, or as a toast where there is none.
    fn tell(&mut self, text: &str) {
        match &mut self.modal {
            Some(Modal::RoomInfo(info)) => info.error = Some(text.to_owned()),
            _ => self.show_toast(text),
        }
    }
}

#[cfg(test)]
mod tests;
