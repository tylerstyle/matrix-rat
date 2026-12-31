//! Opening a menu: which facts about the message, the link, the room, the space or the composer
//! decide what it offers, and the place it hangs from. A right click opens it for what is under the
//! pointer, the key for what is selected.

use crate::action::{Action, Pane};
use crate::app::App;
use crate::menu::{self, Anchor, MessageFacts, Run, Target};
use crate::modal::Modal;
use crate::model::ItemRef;
use crate::ui::hit::HitId;

impl App {
    pub(in crate::app) fn open_message_menu(&mut self, index: usize, at: Anchor) {
        if !self.select_for_menu(index) {
            return;
        }
        let (Some(target), Some(message)) = (self.message_ref(index), self.messages().get(index))
        else {
            return;
        };
        let event = match &message.item {
            Some(ItemRef::Event(id)) => Some(id.as_str()),
            _ => None,
        };
        let room = self.room();
        let can_redact_other =
            room.is_some_and(|r| !message.own && Self::can_redact_message(r, message));
        let can_pin = room.is_some_and(|r| Self::can_pin_message(r, message));
        let can_ban_sender = room.is_some_and(|r| self.sender_to_ban(r, message).is_ok());
        let facts = MessageFacts {
            connected: !self.is_demo(),
            in_thread: self.thread_open(),
            read_markers: self.read_markers,
            permalink: event.is_some_and(|event| {
                menu::permalink(&target.room_id, event, self.user_id.as_deref()).is_some()
            }),
            sender_ignored: message
                .sender_id
                .as_deref()
                .is_some_and(|id| self.is_user_ignored(id)),
            can_redact_other,
            can_pin,
            can_ban_sender,
            permissions_pending: !message.is_system_or_marker()
                && room.is_some_and(|r| !r.is_pending() && !r.power.levels_known),
            audio: self.audio_caps(),
            notes: self.note_caps(),
            can_keep: self.saved_key(index).is_some(),
            picture_plays: message
                .image
                .as_ref()
                .is_some_and(|image| self.images.plays_on_click(image)),
            // (Not a second one while a key is at work.)
            wants_recovery_key: !self.devices.key_at_work
                && message
                    .utd
                    .zip(self.verify.security.as_ref())
                    .is_some_and(|(why, security)| why.recovery_key_helps(security)),
            browser: self.platform.is_browser(),
        };
        let items = menu::message_items(message, facts, &self.keymap);
        let quick = menu::can_react(message, facts.connected).then(|| self.quick_reactions());
        self.show_menu(Target::Message(target), "", items, at);
        if let Some(quick) = quick
            && let Some(Modal::Menu(menu)) = &mut self.modal
        {
            menu.quick_react = Some(quick);
        }
    }

    fn open_link_menu(&mut self, index: usize, link: usize, at: Anchor) {
        if !self.select_for_menu(index) {
            return;
        }
        let url = self.messages().get(index).and_then(|message| {
            crate::rich::Rich::of(message.html.as_deref(), &message.body)
                .links
                .into_iter()
                .nth(link)
        });
        let (Some(message), Some(url)) = (self.message_ref(index), url) else {
            return;
        };
        let title = url.clone();
        self.show_menu(
            Target::Link { message, url },
            &title,
            menu::link_items(),
            at,
        );
    }

    fn open_room_menu(&mut self, index: usize, at: Anchor) {
        let Some(room) = self.rooms.get(index) else {
            return;
        };
        let target = Target::Room {
            id: room.id.clone(),
            kind: room.kind,
        };
        let title = room.name.clone();
        let (in_space, can_add) = self.space_context(&room.id);
        let spaces = menu::RoomSpaces {
            can_add,
            // Only a space we may change: the room info says why the others are not.
            remove_from: in_space
                .filter(|space| space.can_edit)
                .map(|space| space.name),
            catch_up: self.summary_command().is_ok(),
        };
        let items = menu::room_items(room, &spaces, &self.keymap);
        self.show_menu(target, &title, items, at);
    }

    /// The menu of the room list's space line.
    fn open_space_menu(&mut self, at: Anchor) {
        let selected = self.selected_space().map(|space| space.can_edit);
        let title = self.space_name().unwrap_or_else(|| "All rooms".to_owned());
        let items = menu::space_items(selected, &self.keymap);
        let target = Target::Space {
            id: self.space.clone(),
        };
        self.show_menu(target, &title, items, at);
    }

    fn open_composer_menu(&mut self, at: Anchor) {
        let Some(room) = self.room() else {
            return;
        };
        let target = Target::Composer {
            room_id: room.id.clone(),
        };
        let can_attach =
            !room.is_pending() && !matches!(self.compose_mode, crate::app::ComposeMode::Edit(_));
        let has_draft = !self.composer.is_empty() || !self.attachments().is_empty();
        self.set_focus(Pane::Composer);
        let can_record = self.recording_refused().is_none();
        let recording = self.recording().is_some();
        let voice_note = if self.playing_voice_note_here() {
            menu::ComposerVoiceNote::Playing
        } else if self.can_play_voice_note() {
            menu::ComposerVoiceNote::Waiting
        } else {
            menu::ComposerVoiceNote::None
        };
        let mut items = menu::composer_items(
            can_attach,
            can_record,
            recording,
            voice_note,
            has_draft,
            &self.keymap,
        );
        if self.platform.is_browser() && self.coarse_pointer {
            items.insert(0, menu::Item::new("Paste", "", Run::Paste));
        }
        self.show_menu(target, "", items, at);
    }

    /// Where a menu about the message at `index` hangs: next to the message if it is on
    /// screen, else in the pane.
    pub(in crate::app) fn message_anchor(&self, index: usize) -> Anchor {
        match self.hits.rect_of(HitId::Message(index)) {
            Some(rect) => Anchor::below(rect, 4),
            None => self
                .hits
                .rect_of(HitId::Pane(Pane::Timeline))
                .map_or(Anchor::at(0, 0), |pane| Anchor::at(pane.x + 5, pane.y + 1)),
        }
    }

    /// The menu key: the menu of what has the focus, next to it.
    pub(in crate::app) fn open_menu_by_key(&mut self) {
        if self.modal.is_some() || self.images.viewer_open() || self.video_open() {
            return;
        }
        match self.focus {
            Pane::Timeline => {
                let Some(index) = self.timeline.selected else {
                    self.show_toast("No message is selected");
                    return;
                };
                let at = self.message_anchor(index);
                self.open_message_menu(index, at);
            }
            Pane::Sidebar => {
                let Some(index) = self.cursor_room() else {
                    self.show_toast("No room is selected");
                    return;
                };
                let at = self
                    .hits
                    .rect_of(HitId::Room(index))
                    .or_else(|| self.hits.rect_of(HitId::Pane(Pane::Sidebar)))
                    .map_or(Anchor::at(0, 0), |rect| Anchor::below(rect, 4));
                self.open_room_menu(index, at);
            }
            Pane::Composer => {
                // At the cursor, else where the text starts; with no room for any text
                // (a tiny window), in the composer's frame.
                let view = &self.composer_view;
                let at = match view.cursor {
                    Some((column, row)) => Anchor::at(column, row),
                    None if !view.area.is_empty() => Anchor::at(view.area.x, view.area.y),
                    None => self
                        .hits
                        .rect_of(HitId::Pane(Pane::Composer))
                        .map_or(Anchor::at(0, 0), |rect| Anchor::below(rect, 2)),
                };
                self.open_composer_menu(at);
            }
        }
    }

    /// A right click on `hit`.
    pub(super) fn open_menu_at(&mut self, hit: Option<HitId>, at: Anchor) {
        match hit {
            Some(HitId::Link(message, link)) => self.open_link_menu(message, link, at),
            Some(
                HitId::Message(index)
                | HitId::Reaction(index, _)
                | HitId::Image(index)
                | HitId::PlayMedia(index)
                | HitId::NoteButton(index, _)
                | HitId::Thread(index)
                | HitId::CopyCode(index, _)
                | HitId::ReplyQuote(index),
            ) => self.open_message_menu(index, at),
            Some(HitId::Room(index) | HitId::BarRoom(index)) => self.open_room_menu(index, at),
            Some(HitId::Do(Action::SpaceNext | Action::SpacePrev)) => self.open_space_menu(at),
            Some(
                HitId::ComposerText
                | HitId::Attachment(_)
                | HitId::AttachmentPlay(_)
                | HitId::Pane(Pane::Composer),
            ) => {
                self.open_composer_menu(at);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
