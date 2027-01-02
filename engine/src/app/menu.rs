//! The context menu on `App`: opening it by right click or by key, choosing in it, and running what
//! was chosen. What it offers is decided in `crate::menu`.
//!
//! The menu remembers what it is about by id. The thing is looked up again when an entry is run,
//! and a menu whose thing is gone closes (`menu_follow`). That is here: finding the message, the
//! link or the room a menu was opened for, and showing a menu at all.
//!
//! | File | Holds |
//! |---|---|
//! | `menu/opening.rs` | the menu of a message, a link, a room, a space, the composer, by mouse or by key |
//! | `menu/input.rs` | mouse and keys while a menu is open |
//! | `menu/running.rs` | the chosen entry is run |
//! | `menu/quick_react.rs` | the row of emojis for a reaction, which hangs from a message as a menu does |

mod input;
mod opening;
mod quick_react;
mod running;

use super::App;
use crate::action::Pane;
use crate::menu::{self, Anchor, Menu, MessageRef, Target};
use crate::modal::Modal;
use crate::model::{ItemRef, RoomKind};

impl App {
    fn menu_open(&self) -> bool {
        matches!(self.modal, Some(Modal::Menu(_)))
    }

    pub(super) fn message_ref(&self, index: usize) -> Option<MessageRef> {
        let message = self.messages().get(index)?;
        Some(MessageRef {
            room_id: self.room_id()?,
            thread: self.thread_key().map(str::to_owned),
            id: message.id.clone(),
            ids_of: self.ids_of,
            item: message.item.clone(),
            index,
            state: message.state,
            kind: message.kind,
            pinned: message.pinned,
            on_server: matches!(message.item, Some(ItemRef::Event(_))),
        })
    }

    /// Where that message is now, if it is still among the messages shown and still
    /// what the menu was made for: one that was sent, failed or deleted meanwhile
    /// would need other entries (discarding is not deleting).
    pub(super) fn find_message(&self, wanted: &MessageRef) -> Option<usize> {
        let index = self.locate_message(wanted)?;
        wanted.fits(self.messages().get(index)?).then_some(index)
    }

    fn locate_message(&self, wanted: &MessageRef) -> Option<usize> {
        if self.room_id().as_deref() != Some(wanted.room_id.as_str())
            || self.thread_key() != wanted.thread.as_deref()
        {
            return None;
        }
        if wanted.id.is_empty() && wanted.item.is_none() {
            // Demo data has no ids, and nothing comes there: only the user deletes one.
            return (wanted.index < self.messages().len()).then_some(wanted.index);
        }
        self.message_now(wanted.ids_of, &wanted.id, wanted.item.as_ref())
    }

    /// The addresses of the links in the message at `index`, in their order.
    pub(super) fn links_of(&self, index: usize) -> Vec<String> {
        let message = self.messages().get(index);
        message.map_or_else(Vec::new, |message| {
            crate::rich::Rich::of(message.html.as_deref(), &message.body).links
        })
    }

    /// The position of `url` among the links of the message at `index`.
    pub(super) fn find_link(&self, index: usize, url: &str) -> Option<usize> {
        self.links_of(index).iter().position(|link| link == url)
    }

    fn menu_target_alive(&self, target: &Target) -> bool {
        match target {
            Target::Message(message) => self.find_message(message).is_some(),
            Target::Link { message, url } => self
                .find_message(message)
                .is_some_and(|index| self.find_link(index, url).is_some()),
            Target::Room { id, kind } => self.find_room(id, *kind).is_some(),
            Target::Composer { room_id } => self.room_id().as_deref() == Some(room_id.as_str()),
            Target::Space { id } => self.space == *id,
        }
    }

    /// The room a menu is about: its index in `rooms` and its place among the rooms
    /// the list shows. `None` once it has left the list (or what the list is narrowed
    /// to), or has moved to another section, whose menu would be another one.
    fn find_room(&self, id: &str, kind: RoomKind) -> Option<(usize, usize)> {
        let index = self.rooms.iter().position(|room| room.id == id)?;
        if self.rooms[index].kind != kind {
            return None;
        }
        let at = self.visible_rooms().iter().position(|i| *i == index)?;
        Some((index, at))
    }

    /// Closes a menu or standalone Quick-React Pill whose target is no longer present or
    /// no longer matches what it was opened for.
    #[cfg(test)]
    pub(crate) fn menu_follow(&mut self) {
        self.menu_follow_inner();
    }

    #[cfg(not(test))]
    pub(super) fn menu_follow(&mut self) {
        self.menu_follow_inner();
    }

    fn menu_follow_inner(&mut self) {
        match &self.modal {
            Some(Modal::Menu(menu)) if !self.menu_target_alive(&menu.target) => {
                self.modal = None;
            }
            Some(Modal::QuickReact(qr)) if self.find_message(&qr.target).is_none() => {
                self.modal = None;
            }
            _ => {}
        }
    }

    pub(super) fn show_menu(
        &mut self,
        target: Target,
        title: &str,
        mut items: Vec<menu::Item>,
        at: Anchor,
    ) {
        menu::filter_for_platform_with_voice(
            &mut items,
            self.platform,
            self.browser_voice_enabled(),
        );
        match Menu::new(target, title, items, at) {
            Some(menu) => self.open_modal(Modal::Menu(menu)),
            None => self.show_toast("Nothing to do here"),
        }
        self.dirty = true;
    }

    /// The message becomes the selected one, as with a click.
    fn select_for_menu(&mut self, index: usize) -> bool {
        if !self.selectable(index) {
            return false;
        }
        self.set_focus(Pane::Timeline);
        self.timeline.selected = Some(index);
        true
    }
}

#[cfg(test)]
mod tests;
