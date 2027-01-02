//! Moderation actions, pinned messages popup, and message forwarding on `App`.

use std::collections::HashSet;

use super::App;
use crate::action::Pane;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::{DirectSend, MatrixCmd};
use crate::modal::{Modal, PinnedPopup, ReasonConfirmKind, ReasonConfirmPopup};
use crate::model::{ItemRef, Message, MsgKind, PinnedMessage, ReadBy, Room, SendState};
use crate::palette::{ForwardTarget, Palette};
use crate::person::{self, Doing, Person, PersonStep};
use crate::text::sanitize_line;
use crate::time::Instant;
use crate::ui::hit::InputTarget;

/// The way out of a room, where there is no window with a button for it.
pub(super) const LEAVE: &str = "/leave";
const CANNOT_FORWARD_NOW: &str = "Not connected; cannot forward message right now";

impl App {
    pub(super) fn can_redact_message(room: &Room, message: &Message) -> bool {
        if message.is_system_or_marker()
            || message.kind == MsgKind::Redacted
            || message.state != SendState::Sent
        {
            return false;
        }
        message.own || room.power.can_redact_other
    }

    pub(super) fn can_pin_message(room: &Room, message: &Message) -> bool {
        !message.is_system_or_marker()
            && message.kind != MsgKind::Redacted
            && message.state == SendState::Sent
            && room.power.can_pin
            && (message.event_id().is_some() || !message.id.is_empty())
    }

    pub(super) fn can_forward_message(message: &Message) -> bool {
        !message.is_system_or_marker()
            && message.kind != MsgKind::Redacted
            && message.kind != MsgKind::Undecryptable
            && message.state == SendState::Sent
    }

    /// The sender of `message`, to be banned, or why they cannot be.
    pub(super) fn sender_to_ban(&self, room: &Room, message: &Message) -> Result<Person, String> {
        let sender = message.sender_id.as_deref();
        let Some(user_id) = sender.filter(|_| !message.is_system_or_marker()) else {
            return Err("No user identity is available for this message".to_owned());
        };
        // Whom a ban is for is not left to a name someone else has too.
        let name = sanitize_line(&message.sender_name());
        // (What we sent ourselves is ours, whatever the account is called.)
        let own = message.own.then_some(user_id).or(self.user_id.as_deref());
        let who = Person::in_room(room, own, user_id, name);
        match person::refusal(PersonStep::Ban, &who, LEAVE) {
            Some(why) => Err(person::as_notice(self.or_unreached(why))),
            None => Ok(who),
        }
    }

    /// Why the messages of others cannot be deleted in `room`, if that is so.
    fn not_to_be_deleted(room: &Room) -> Option<String> {
        let why = "You do not have permission to delete other people's messages";
        (!room.power.can_redact_other).then(|| room.refusal(why))
    }

    pub(super) fn open_redact_confirm(&mut self, index: usize) {
        let Some(room) = self.room() else {
            return;
        };
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if message.is_system_or_marker()
            || message.kind == MsgKind::Redacted
            || message.state != SendState::Sent
        {
            return;
        }
        if !message.own
            && let Some(why) = Self::not_to_be_deleted(room)
        {
            return self.show_toast(self.or_unreached(why));
        }
        let Some(item) = message.item.clone().or_else(|| {
            (!message.id.is_empty() && self.is_demo()).then(|| ItemRef::Event(message.id.clone()))
        }) else {
            return;
        };
        let room_id = room.id.clone();
        // With the user ID where someone else goes by the same name.
        let sender = sanitize_line(&message.sender_name());
        let preview = sanitize_line(&message.body);
        self.open_modal(Modal::ReasonConfirm(ReasonConfirmPopup::redact(
            room_id,
            item,
            sender,
            preview,
            message.own,
        )));
    }

    pub(super) fn open_ban_confirm_from_message(&mut self, index: usize) {
        let Some(room) = self.room() else {
            return;
        };
        let Some(message) = self.messages().get(index) else {
            return;
        };
        let who = match self.sender_to_ban(room, message) {
            Ok(who) => who,
            Err(why) => return self.show_toast(why),
        };
        let room_id = room.id.clone();
        self.open_modal(Modal::ReasonConfirm(ReasonConfirmPopup::ban(
            room_id,
            who.user_id,
            who.name,
        )));
    }

    pub(super) fn on_reason_confirm_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        let Some(Modal::ReasonConfirm(popup)) = &mut self.modal else {
            return;
        };
        popup.error = None;
        if mods == KeyModifiers::NONE && code == KeyCode::Tab {
            popup.step(1);
            return;
        }
        if code == KeyCode::BackTab {
            popup.step(-1);
            return;
        }
        if mods == KeyModifiers::NONE
            && matches!(code, KeyCode::Left | KeyCode::Right)
            && !popup.on_reason()
        {
            popup.flip_button();
            return;
        }
        if mods == KeyModifiers::NONE && code == KeyCode::Enter {
            if popup.on_cancel() {
                self.modal = None;
            } else {
                self.submit_reason_confirm();
            }
            return;
        }
        if popup.on_reason() {
            self.type_in(InputTarget::ReasonConfirm, code, mods);
        }
    }

    /// Does what the reason window asks. Where it cannot be done now, the window stays with
    /// what was typed and says why.
    pub(super) fn submit_reason_confirm(&mut self) {
        let Some(Modal::ReasonConfirm(popup)) = &self.modal else {
            return;
        };
        let (doing, room_id, user_id, name) = match popup.kind.clone() {
            ReasonConfirmKind::Redact {
                room_id, item, own, ..
            } => {
                let reason = person::reason(popup.reason.as_str());
                return self.delete_for_a_reason(room_id, item, own, reason);
            }
            ReasonConfirmKind::Ban {
                room_id,
                user_id,
                user_name,
            } => (Doing::Ban, room_id, user_id, user_name),
            ReasonConfirmKind::Kick {
                room_id,
                user_id,
                user_name,
            } => (Doing::Remove, room_id, user_id, user_name),
            ReasonConfirmKind::Unban {
                room_id,
                user_id,
                user_name,
            } => (Doing::Unban, room_id, user_id, user_name),
        };
        let own = self.user_id.as_deref();
        // (A room that is not listed here any more: the server says what it thinks of it.)
        let room = self.rooms.iter().find(|room| room.id == room_id);
        let refused = room.and_then(|room| {
            let who = Person::in_room(room, own, &user_id, name);
            person::refusal(doing.step(), &who, LEAVE)
        });
        if let Some(why) = refused {
            return self.reason_refused(why);
        }
        if !self.worker_live() {
            return self.reason_refused(self.offline_or_demo_reason().to_owned());
        }
        let typed = popup.reason.as_str().to_owned();
        self.modal = None;
        let request = self.next_request();
        let (command, _) = person::send(doing, request, room_id, user_id, &typed);
        self.send_matrix(command);
    }

    fn reason_refused(&mut self, why: String) {
        let why = self.or_unreached(why);
        if let Some(Modal::ReasonConfirm(popup)) = &mut self.modal {
            popup.error = Some(why);
        }
    }

    /// `own`: it is our own message, which needs no permission.
    pub(super) fn delete_for_a_reason(
        &mut self,
        room_id: String,
        item: ItemRef,
        own: bool,
        reason: Option<String>,
    ) {
        if self.is_demo() {
            self.modal = None;
            if self.room_id().as_deref() == Some(room_id.as_str())
                && let Some(idx) = self.messages().iter().position(|m| {
                    m.item.as_ref() == Some(&item)
                        || matches!(&item, ItemRef::Event(id) if id == &m.id)
                })
            {
                self.remove_demo_message(idx);
                self.show_toast("Message deleted");
            }
            return;
        }
        let room = self.rooms.iter().find(|room| room.id == room_id);
        if !own && let Some(why) = room.and_then(Self::not_to_be_deleted) {
            return self.reason_refused(why);
        }
        if !self.worker_live() {
            return self.reason_refused(self.offline_or_demo_reason().to_owned());
        }
        self.modal = None;
        self.edits.is_deleted(&item);
        self.send_matrix(MatrixCmd::Redact {
            room_id,
            item,
            reason,
        });
    }

    pub(super) fn toggle_pin_message(&mut self, index: Option<usize>) {
        let Some(index) = index.or(self.timeline.selected) else {
            return;
        };
        let Some(room) = self.room() else {
            return;
        };
        if !room.power.can_pin {
            let why = room.refusal("You do not have permission to pin messages");
            self.show_toast(self.or_unreached(why));
            return;
        }
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if !Self::can_pin_message(room, message) {
            self.show_toast("This message cannot be pinned");
            return;
        }
        let room_id = room.id.clone();
        let next_pinned = !message.pinned;
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot change pinned messages right now");
                return;
            }
            let Some(event_id) = message.event_id().map(str::to_owned) else {
                self.show_toast("This message has no event ID yet");
                return;
            };
            self.send_matrix(MatrixCmd::Pin {
                room_id,
                event_id,
                pinned: next_pinned,
            });
            return;
        }
        // Demo mode: toggle pin locally on room + open thread without disturbing unread state.
        let msg_id = message
            .event_id()
            .map_or_else(|| message.id.clone(), str::to_owned);
        self.apply_demo_pin(&room_id, &msg_id, next_pinned);
        self.show_toast(if next_pinned {
            "Message pinned"
        } else {
            "Message unpinned"
        });
    }

    fn apply_demo_pin(&mut self, room_id: &str, event_id: &str, pinned: bool) {
        let mut changed = false;
        if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id) {
            if pinned {
                if !room.pinned_ids.iter().any(|id| id == event_id) {
                    room.pinned_ids.push(event_id.to_owned());
                }
            } else {
                room.pinned_ids.retain(|id| id != event_id);
            }
            for msg in &mut room.messages {
                if msg.id == event_id || msg.event_id() == Some(event_id) {
                    changed |= msg.pinned != pinned;
                    msg.pinned = pinned;
                }
            }
        }
        self.marks_changed(room_id, changed);
        self.sync_open_thread_pinned_flags(room_id);
    }

    /// The open room's pinned messages.
    pub(super) fn open_pinned(&mut self) {
        if let Some(room_id) = self.room_id() {
            self.open_pinned_of(&room_id);
        }
    }

    /// The pinned messages of any room in the list: the room info asks for the room it
    /// is about, which need not be the open one (and none may be open).
    pub(super) fn open_pinned_of(&mut self, room_id: &str) {
        let Some(room) = self.rooms.iter().find(|room| room.id == room_id) else {
            return;
        };
        if room.is_pending() {
            self.show_toast(room.kind.pending_hint());
            return;
        }
        let room_id = room.id.clone();
        let room_name = room.name.clone();
        let can_pin = room.power.can_pin;
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot load pinned messages right now");
                return;
            }
            self.open_modal(Modal::Pinned(PinnedPopup::open(
                room_id.clone(),
                room_name,
                can_pin,
            )));
            self.send_matrix(MatrixCmd::FetchPinned { room_id });
            return;
        }
        let items = self.collect_demo_pinned(&room_id);
        let mut popup = PinnedPopup::open(room_id, room_name, can_pin);
        popup.set_items(items, None);
        self.open_modal(Modal::Pinned(popup));
    }

    fn collect_demo_pinned(&self, room_id: &str) -> Vec<PinnedMessage> {
        let Some(room) = self.rooms.iter().find(|r| r.id == room_id) else {
            return Vec::new();
        };
        let mut items = Vec::new();
        for msg in &room.messages {
            if !msg.pinned || msg.kind == MsgKind::Redacted {
                continue;
            }
            let ignored = msg
                .sender_id
                .as_deref()
                .is_some_and(|id| self.is_user_ignored(id));
            if ignored {
                continue;
            }
            items.push(PinnedMessage {
                event_id: msg.event_id().map_or_else(|| msg.id.clone(), str::to_owned),
                sender: msg.sender.clone(),
                sender_id: msg.sender_id.clone(),
                day: msg.day.clone(),
                date: msg.date,
                time: msg.time.clone(),
                snippet: sanitize_line(&msg.body),
                redacted: false,
                undecryptable: false,
                ignored: false,
            });
        }
        items
    }

    pub(super) fn on_pinned_key(&mut self, code: KeyCode, mods: KeyModifiers) {
        match (code, mods) {
            (KeyCode::Enter, KeyModifiers::NONE) => {
                if self.row_key_counts() {
                    self.activate_pinned_selected();
                }
            }
            (KeyCode::Delete, KeyModifiers::NONE) | (KeyCode::Char('u'), KeyModifiers::NONE) => {
                self.unpin_pinned(None)
            }
            _ => {}
        }
    }

    pub(super) fn activate_pinned_at(&mut self, index: usize) {
        if let Some(Modal::Pinned(popup)) = &mut self.modal {
            popup.point_at(index);
        }
        self.activate_pinned_selected();
    }

    fn activate_pinned_selected(&mut self) {
        let Some(Modal::Pinned(popup)) = &self.modal else {
            return;
        };
        let Some(item) = popup.selected_item() else {
            return;
        };
        let room_id = popup.room_id.clone();
        let event_id = item.event_id.clone();
        self.modal = None;
        self.jump_to_event(room_id, event_id, None);
    }

    pub(super) fn unpin_pinned_at(&mut self, index: usize) {
        self.unpin_pinned(Some(index));
    }

    /// Unpins the message at `index` of the list, which was clicked, or the highlighted one.
    /// The highlight stays where it is.
    fn unpin_pinned(&mut self, index: Option<usize>) {
        let counts = match index {
            Some(_) => self.row_click_counts(index),
            None => self.row_key_counts(),
        };
        if !counts {
            return;
        }
        let is_demo = self.is_demo();
        let worker_live = self.worker_live();
        let Some(Modal::Pinned(popup)) = &mut self.modal else {
            return;
        };
        if !popup.can_pin {
            return;
        }
        let item = match index {
            Some(index) => popup.items.get(index),
            None => popup.selected_item(),
        };
        let Some(item) = item else {
            return;
        };
        let room_id = popup.room_id.clone();
        let event_id = item.event_id.clone();
        if !is_demo {
            if !worker_live {
                self.show_toast("Not connected; cannot unpin message right now");
                return;
            }
            self.send_matrix(MatrixCmd::Pin {
                room_id,
                event_id,
                pinned: false,
            });
            return;
        }
        popup.remove_event(&event_id);
        self.apply_demo_pin(&room_id, &event_id, false);
        self.show_toast("Message unpinned");
    }

    /// Marks the pinned ones of `messages`. Whether that changed any.
    fn apply_pinned_set(
        messages: &mut [Message],
        pinned_set: &HashSet<&str>,
        fallback_id: bool,
    ) -> bool {
        let mut changed = false;
        for message in messages {
            let pinned = message
                .event_id()
                .or_else(|| (fallback_id && !message.id.is_empty()).then_some(message.id.as_str()))
                .is_some_and(|id| pinned_set.contains(id));
            changed |= message.pinned != pinned;
            message.pinned = pinned;
        }
        changed
    }

    /// The marks of messages of this room changed (or not, without `changed`). In the open room
    /// they stand in rows that are laid out already: those are laid out again.
    fn marks_changed(&mut self, room_id: &str, changed: bool) {
        if changed && self.room_id().as_deref() == Some(room_id) {
            self.timeline_rev += 1;
        }
    }

    pub(super) fn on_pinned_events(&mut self, room_id: String, pinned_ids: Vec<String>) {
        let pinned_set: HashSet<&str> = pinned_ids.iter().map(String::as_str).collect();
        let mut changed = false;
        if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id) {
            changed = Self::apply_pinned_set(&mut room.messages, &pinned_set, false);
            room.pinned_ids = pinned_ids;
        }
        self.marks_changed(&room_id, changed);
        self.sync_open_thread_pinned_flags(&room_id);
        if let Some(Modal::Pinned(popup)) = &self.modal
            && popup.room_id == room_id
            && self.worker_live()
        {
            self.send_matrix(MatrixCmd::FetchPinned { room_id });
        }
    }

    pub(super) fn on_pinned_list(
        &mut self,
        room_id: String,
        mut items: Vec<PinnedMessage>,
        error: Option<String>,
    ) {
        for item in &mut items {
            if item
                .sender_id
                .as_deref()
                .is_some_and(|uid| self.ignored_users.contains(uid))
            {
                item.sender = "Ignored user".to_owned();
                item.sender_id = None;
                item.snippet = "Message from an ignored user".to_owned();
                item.ignored = true;
            }
        }
        let can_pin = self
            .rooms
            .iter()
            .find(|r| r.id == room_id)
            .is_some_and(|r| r.power.can_pin);
        if let Some(Modal::Pinned(popup)) = &mut self.modal
            && popup.room_id == room_id
        {
            popup.can_pin = can_pin;
            popup.set_items(items, error);
        }
    }

    pub(super) fn sync_pinned_flags(&mut self, room_id: &str) {
        let Some(pinned_ids) = self
            .rooms
            .iter()
            .find(|r| r.id == room_id)
            .map(|r| r.pinned_ids.clone())
        else {
            return;
        };
        let pinned_set: HashSet<&str> = pinned_ids.iter().map(String::as_str).collect();
        let fallback_id = self.is_demo();
        let mut changed = false;
        if let Some(room) = self.rooms.iter_mut().find(|r| r.id == room_id) {
            changed = Self::apply_pinned_set(&mut room.messages, &pinned_set, fallback_id);
        }
        self.marks_changed(room_id, changed);
        self.sync_open_thread_pinned_flags(room_id);
    }

    fn sync_open_thread_pinned_flags(&mut self, room_id: &str) {
        let Some(pinned_ids) = self
            .rooms
            .iter()
            .find(|r| r.id == room_id)
            .map(|r| r.pinned_ids.clone())
        else {
            return;
        };
        if self.room_id().as_deref() != Some(room_id) {
            return;
        }
        let pinned_set: HashSet<&str> = pinned_ids.iter().map(String::as_str).collect();
        let fallback_id = self.is_demo();
        if let Some(thread) = &mut self.threads.open {
            thread.apply_pinned(&pinned_set, fallback_id);
        }
    }

    pub(super) fn open_forward_picker(&mut self, index: Option<usize>) {
        let Some(index) = index.or(self.timeline.selected) else {
            return;
        };
        let Some(room) = self.room() else {
            return;
        };
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if !Self::can_forward_message(message) {
            let reason = if message.kind == MsgKind::Redacted {
                "Deleted messages cannot be forwarded"
            } else if message.state != SendState::Sent {
                "Unsent messages cannot be forwarded"
            } else if message.kind == MsgKind::Undecryptable {
                "Encrypted messages that cannot be decrypted cannot be forwarded"
            } else {
                "This message cannot be forwarded"
            };
            self.show_toast(reason);
            return;
        }
        let from_room_id = room.id.clone();
        let event_id = message
            .event_id()
            .map(str::to_owned)
            .unwrap_or_else(|| message.id.clone());
        if !self.is_demo() && message.event_id().is_none() {
            self.show_toast("This message cannot be forwarded yet");
            return;
        }
        // (Before the list of rooms: a choice there would be for nothing.)
        if !self.can_send_directly() {
            self.show_toast(CANNOT_FORWARD_NOW);
            return;
        }
        let preview = sanitize_line(&message.body);
        let preview = if preview.is_empty() {
            sanitize_line(&message.sender)
        } else {
            preview
        };
        let ctx = self.palette_context();
        let target = ForwardTarget {
            from_room_id,
            event_id,
            preview,
        };
        self.open_modal(Modal::Palette(Palette::open_forward(&ctx.rooms, target)));
    }

    /// Whether something that goes past the send queue may be sent: nothing would keep it for later.
    pub(super) fn can_send_directly(&self) -> bool {
        self.is_demo() || self.worker_live() && !self.connection_lost()
    }

    pub(super) fn forward_to_room(&mut self, target: ForwardTarget, to_room_id: String) {
        if !self.is_demo() {
            if !self.can_send_directly() {
                self.show_toast(CANNOT_FORWARD_NOW);
                return;
            }
            let number = self.direct_retries.number_for(&DirectSend::Forward {
                from_room_id: target.from_room_id.clone(),
                event_id: target.event_id.clone(),
                to_room_id: to_room_id.clone(),
            });
            self.send_matrix(MatrixCmd::Forward {
                from_room_id: target.from_room_id,
                event_id: target.event_id,
                to_room_id,
                number,
            });
            return;
        }
        let source = self
            .rooms
            .iter()
            .find(|r| r.id == target.from_room_id)
            .and_then(|r| {
                r.messages.iter().find(|m| {
                    m.id == target.event_id || m.event_id() == Some(target.event_id.as_str())
                })
            })
            .cloned()
            .or_else(|| {
                self.threads
                    .open
                    .as_ref()
                    .and_then(|t| t.find_message(&target.event_id).cloned())
            });
        let Some(mut copy) = source else {
            self.show_toast("Message is no longer available");
            return;
        };
        if !Self::can_forward_message(&copy) {
            self.show_toast("This message cannot be forwarded");
            return;
        }
        copy.id = format!("fwd-{}", self.next_request());
        copy.item = Some(ItemRef::Event(copy.id.clone()));
        copy.sender = "You".to_owned();
        copy.sender_id = self.user_id.clone();
        copy.own = true;
        copy.time = "now".to_owned();
        copy.state = SendState::Sent;
        copy.edited = false;
        copy.pinned = false;
        copy.reply_to = None;
        copy.reply_event = None;
        copy.thread = None;
        copy.reactions.clear();
        copy.read_by = ReadBy::default();
        copy.shield = None;
        copy.mentions = None;
        if let Some(dest) = self.rooms.iter_mut().find(|r| r.id == to_room_id) {
            let preview = sanitize_line(&copy.body);
            dest.preview = (!preview.is_empty()).then_some(preview);
            dest.messages.push(copy);
            // It may be the open room: its rows are laid out again.
            self.timeline_rev += 1;
            self.show_forward_toast(to_room_id, String::new());
        }
    }

    pub(super) fn on_forward_result(
        &mut self,
        to_room_id: String,
        to_room_name: String,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => self.show_forward_toast(to_room_id, to_room_name),
            // (A whole sentence, and not always that it failed.)
            Err(err) => self.show_toast(err),
        }
    }

    pub(super) fn show_forward_toast(&mut self, room_id: String, fallback_name: String) {
        let name = self
            .rooms
            .iter()
            .find(|r| r.id == room_id)
            .map(|r| sanitize_line(&r.name))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                let fallback = sanitize_line(&fallback_name);
                if fallback.is_empty() {
                    room_id.clone()
                } else {
                    fallback
                }
            });
        let now = Instant::now();
        self.toast = Some((format!("Forwarded to {name}"), now));
        self.toast_truncated = false;
        self.toast_room = Some((room_id, now));
    }

    pub(super) fn click_forward_toast(&mut self) {
        let Some((room_id, _)) = self.toast_room.take() else {
            return;
        };
        self.toast = None;
        self.toast_truncated = false;
        let Some(index) = self.find_joined_room(&room_id) else {
            self.show_toast("That room is no longer available");
            return;
        };
        if self.space.is_some() && !self.space_rooms.contains(&room_id) {
            self.select_space(None);
        }
        // A thread open here is left as any room change leaves it (`open_room`).
        self.open_room(index);
        if let Some(at) = self.visible_rooms().iter().position(|i| *i == index) {
            self.sidebar.cursor = at;
            self.sidebar.reveal_cursor = true;
        }
        self.set_focus(Pane::Composer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::Action;
    use crate::app::NOT_CONNECTED;
    use crate::input::{
        InputEvent, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use crate::matrix::{
        Change, ManageCmd, ManageEvent, MatrixEvent, MatrixHandle, MemberRole, RoomDetails,
        RoomMember, SyncStatus,
    };
    use crate::model::{MsgKind, RoomPower, SendState};
    use crate::time::given::GivenClock;
    use crate::ui;
    use crate::ui::hit::HitId;
    use crate::verify::GUARD;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    const ROOM_A: &str = "!a:example.org";
    const ROOM_B: &str = "!b:example.org";
    const ALICE: &str = "@alice:example.org";
    const BOB: &str = "@bob:example.org";
    const CAROL: &str = "@carol:example.org";

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn key_mod(code: KeyCode, mods: KeyModifiers) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, mods))
    }

    fn click(col: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: col,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    fn screen(app: &mut App, terminal: &mut Terminal<TestBackend>) -> String {
        terminal.draw(|f| ui::draw(f, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn find(text: &str, needle: &str) -> (u16, u16) {
        for (row, line) in text.lines().enumerate() {
            if let Some(byte) = line.find(needle) {
                let col = crate::text::width(&line[..byte]);
                return (col as u16, row as u16);
            }
        }
        panic!("{needle:?} not on screen:\n{text}");
    }

    fn drain_cmds(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
        let mut out = Vec::new();
        while let Ok(cmd) = commands.try_recv() {
            out.push(cmd);
        }
        out
    }

    fn summary(id: &str, name: &str) -> crate::matrix::RoomSummary {
        crate::matrix::RoomSummary {
            encrypted: false,
            id: id.into(),
            name: name.into(),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            preview: None,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            call_participants: 0,
            lineage: Default::default(),
        }
    }

    fn sample_msg(id: &str, sender: &str, sender_id: &str, body: &str, own: bool) -> Message {
        Message {
            id: id.into(),
            item: Some(ItemRef::Event(format!("${id}:example.org"))),
            sender: sender.into(),
            sender_id: Some(sender_id.into()),
            body: body.into(),
            day: "Today".into(),
            time: "12:00".into(),
            kind: MsgKind::Text,
            own,
            ..Message::default()
        }
    }

    fn connected() -> (App, Terminal<TestBackend>, UnboundedReceiver<MatrixCmd>) {
        let (handle, commands) = MatrixHandle::for_test();
        let config = crate::config::Config::default();
        let mut app = App::new(&config, std::path::PathBuf::new(), Some(handle));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: ALICE.into(),
        });
        app.on_matrix(MatrixEvent::Rooms(vec![
            summary(ROOM_A, "Rats"),
            summary(ROOM_B, "Design"),
        ]));
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM_A.into(),
            generation: app.generation,
            messages: vec![
                sample_msg("e1", "bob", BOB, "hello from bob", false),
                sample_msg("e2", "alice", ALICE, "own message", true),
            ],
            reached_start: false,
            detached: None,
        });
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|f| ui::draw(f, &mut app)).unwrap();
        (app, terminal, commands)
    }

    fn power(redact: bool, ban: bool, unban: bool, pin: bool, roles: bool) -> RoomPower {
        let mut member_levels = std::collections::HashMap::new();
        member_levels.insert(ALICE.into(), 100);
        member_levels.insert(BOB.into(), 0);
        member_levels.insert(CAROL.into(), 50);
        RoomPower {
            levels_known: true,
            own_level: 100,
            own_is_creator: false,
            can_redact_other: redact,
            can_ban: ban,
            can_unban: unban,
            can_kick: ban,
            can_pin: pin,
            can_change_roles: roles,
            can_invite: true,
            can_rename: roles,
            can_set_topic: roles,
            users_default: 0,
            creators: Vec::new(),
            member_levels,
        }
    }

    fn menu_labels(app: &App) -> Vec<&str> {
        let Some(Modal::Menu(menu)) = &app.modal else {
            return Vec::new();
        };
        menu.items.iter().map(|it| it.label.as_str()).collect()
    }

    #[test]
    fn redact_permissions_reason_popup_own_message_and_unread_line() {
        let clock = GivenClock::start();
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);

        // Place an unread ReadMarker above bob's message so we can prove redaction keeps it.
        app.unread.settle_immediately();
        app.begin_unread_line();
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM_A.into(),
            generation: app.generation,
            messages: vec![
                Message {
                    id: "marker".into(),
                    kind: MsgKind::ReadMarker,
                    ..Message::default()
                },
                sample_msg("e1", "bob", BOB, "hello from bob", false),
                sample_msg("e2", "alice", ALICE, "own message", true),
            ],
            reached_start: false,
            detached: None,
        });
        assert!(app.messages().iter().any(|m| m.kind == MsgKind::ReadMarker));

        // Without can_redact_other: bob's menu hides Delete… and Del does nothing.
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        assert_eq!(app.messages()[app.timeline.selected.unwrap()].id, "e1");
        app.perform(Action::ContextMenu);
        assert!(!menu_labels(&app).iter().any(|l| l.starts_with("Delete")));
        app.on_event(key(KeyCode::Esc));
        app.perform(Action::Delete);
        assert!(app.modal.is_none());
        assert!(drain_cmds(&mut commands).is_empty());

        // Own message still uses menu double-confirm ("Delete" -> "Again to delete") without ReasonConfirmPopup.
        app.perform(Action::SelectNewer);
        assert_eq!(app.messages()[app.timeline.selected.unwrap()].id, "e2");
        app.perform(Action::ContextMenu);
        assert!(menu_labels(&app).contains(&"Delete"));
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Delete");
        app.on_event(click(col, row));
        assert!(drain_cmds(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "Again to delete");
        app.clicks_apart();
        app.on_event(click(col, row));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Redact { room_id, item: ItemRef::Event(id), reason: None }]
                if room_id == ROOM_A && id == "$e2:example.org"
        ));

        // Grant moderation redact power: bob's message menu shows "Delete…" and opens ReasonConfirmPopup.
        app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM_A.into(),
            power: power(true, false, false, false, false),
        });
        app.perform(Action::SelectOlder);
        assert_eq!(app.messages()[app.timeline.selected.unwrap()].id, "e1");
        app.perform(Action::ContextMenu);
        let labels = menu_labels(&app);
        assert!(labels.contains(&"Delete…"), "{labels:?}");
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Delete…");
        // (No key of the user's has opened this menu: for the app it is news.)
        clock.pass(GUARD);
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::ReasonConfirm(_))));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Delete message");
        type_text(&mut app, "off-topic spam");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Redact {
                room_id,
                item: ItemRef::Event(id),
                reason: Some(r),
            }] if room_id == ROOM_A && id == "$e1:example.org" && r == "off-topic spam"
        ));

        // Replacing e2 (below ReadMarker above e1) with Redacted leaves ReadMarker in place and removes Delete/Forward.
        let mut redacted = sample_msg("e2", "bob", BOB, "", false);
        redacted.kind = MsgKind::Redacted;
        redacted.item = None;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM_A.into(),
            generation: app.generation,
            messages: vec![
                sample_msg("e1", "bob", BOB, "hello from bob", false),
                redacted,
            ],
            reached_start: false,
            detached: None,
        });
        assert!(app.messages().iter().any(|m| m.kind == MsgKind::ReadMarker));
        assert!(!App::can_forward_message(&app.messages()[2]));
    }

    /// Our own message with a reason: the menu entry opens the reason popup, which sends
    /// the deletion with the reason. Del still deletes at once, without one.
    #[test]
    fn our_own_message_is_deleted_with_a_reason() {
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);
        app.perform(Action::Focus(Pane::Timeline));
        app.timeline.selected = app.messages().iter().position(|m| m.id == "e2");
        app.perform(Action::ContextMenu);
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Delete with a reason…");
        app.on_event(click(col, row));
        assert!(matches!(app.modal, Some(Modal::ReasonConfirm(_))));
        assert!(drain_cmds(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "Delete message");
        type_text(&mut app, "sent to the wrong room");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Redact { room_id, item: ItemRef::Event(id), reason: Some(r) }]
                    if room_id == ROOM_A && id == "$e2:example.org" && r == "sent to the wrong room"
            ),
            "{sent:?}"
        );

        // The action itself, as from the palette or a key of the user's: the same popup.
        app.perform(Action::DeleteWithReason);
        assert!(matches!(app.modal, Some(Modal::ReasonConfirm(_))));
        app.on_event(key(KeyCode::Esc));
        assert!(app.modal.is_none());
        assert!(drain_cmds(&mut commands).is_empty());
        // Someone else's message: not ours to give a reason for this way.
        app.perform(Action::SelectOlder);
        assert_eq!(app.messages()[app.timeline.selected.unwrap()].id, "e1");
        app.perform(Action::ContextMenu);
        assert!(!menu_labels(&app).contains(&"Delete with a reason…"));
    }

    /// Where two members go by one name, a ban, a deletion and a report name the
    /// member with their user ID: whom they are about is not left to a guess.
    #[test]
    fn dialogs_about_one_of_two_of_a_name_show_the_id() {
        let (mut app, _terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM_A.into(),
            power: power(true, true, true, false, true),
        });
        let namesake = |id: &str, sender_id: &str, body: &str| Message {
            sender_ambiguous: true,
            ..sample_msg(id, "bob", sender_id, body, false)
        };
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM_A.into(),
            generation: app.generation,
            messages: vec![
                namesake("e1", BOB, "hello from bob"),
                namesake("e3", "@bob:elsewhere.org", "the other bob"),
            ],
            reached_start: false,
            detached: None,
        });
        drain_cmds(&mut commands);

        app.open_ban_confirm_from_message(0);
        let Some(Modal::ReasonConfirm(popup)) = &app.modal else {
            panic!("no ban dialog");
        };
        assert!(
            matches!(&popup.kind, ReasonConfirmKind::Ban { user_name, .. }
                if user_name == "bob (@bob:example.org)")
        );
        app.modal = None;
        app.open_redact_confirm(1);
        let Some(Modal::ReasonConfirm(popup)) = &app.modal else {
            panic!("no delete dialog");
        };
        assert!(
            matches!(&popup.kind, ReasonConfirmKind::Redact { sender_name, .. }
                if sender_name == "bob (@bob:elsewhere.org)")
        );
        app.modal = None;
        app.open_report_modal(1);
        let Some(Modal::Report(form)) = &app.modal else {
            panic!("no report form");
        };
        assert_eq!(form.sender_name, "bob (@bob:elsewhere.org)");
    }

    /// One window of each kind, about bob or a message of his.
    fn reason_windows() -> [ReasonConfirmPopup; 4] {
        let (room, id, name) = (ROOM_A.to_owned(), BOB.to_owned(), "bob".to_owned());
        [
            ReasonConfirmPopup::kick(room.clone(), id.clone(), name.clone()),
            ReasonConfirmPopup::ban(room.clone(), id.clone(), name.clone()),
            ReasonConfirmPopup::unban(room.clone(), id, name.clone()),
            deletion(room, false),
        ]
    }

    fn deletion(room_id: String, own: bool) -> ReasonConfirmPopup {
        let item = ItemRef::Event("$e1:example.org".into());
        ReasonConfirmPopup::redact(room_id, item, "bob".into(), "hello".into(), own)
    }

    /// What the reason window asks about somebody, or about a message, is not lost where it
    /// cannot be done: it stays open with what was typed, says why, and does it later.
    #[test]
    fn the_reason_window_stays_where_it_cannot_be_done() {
        let all = power(true, true, true, false, false);
        let nothing = power(false, false, false, false, false);
        let not_yet = RoomPower {
            levels_known: false,
            ..nothing.clone()
        };
        let room_a = |power| MatrixEvent::RoomPower {
            room_id: ROOM_A.into(),
            power,
        };
        for size in [(100, 30), (80, 24), (41, 23), (36, 23), (41, 12)] {
            for popup in reason_windows() {
                // (Every kind has its line here, and its window above.)
                let (may_not, sends) = match &popup.kind {
                    ReasonConfirmKind::Kick { .. } => {
                        ("You are not allowed to remove bob here.", "Kick")
                    }
                    ReasonConfirmKind::Ban { .. } => {
                        ("You are not allowed to ban bob here.", "Ban")
                    }
                    ReasonConfirmKind::Unban { .. } => {
                        ("You are not allowed to unban bob here.", "Unban")
                    }
                    ReasonConfirmKind::Redact { .. } => (
                        "You do not have permission to delete other people's messages",
                        "Redact",
                    ),
                };
                let offline = MatrixEvent::Sync(SyncStatus::Offline);
                for (events, why) in [
                    (vec![MatrixEvent::SessionRestarting], NOT_CONNECTED),
                    (
                        vec![room_a(not_yet.clone())],
                        crate::manage::PERMISSIONS_NOT_YET,
                    ),
                    (
                        vec![room_a(not_yet.clone()), offline],
                        crate::not_yet::UNREACHED,
                    ),
                    (vec![room_a(nothing.clone())], may_not),
                ] {
                    let (mut app, _, mut commands) = connected();
                    let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                    app.on_matrix(room_a(all.clone()));
                    app.open_modal(Modal::ReasonConfirm(popup.clone()));
                    type_text(&mut app, "spam");
                    for event in events {
                        app.on_matrix(event);
                    }
                    drain_cmds(&mut commands);
                    app.on_event(key(KeyCode::Enter));
                    let what = format!("{size:?} {sends}: {why}");
                    assert!(drain_cmds(&mut commands).is_empty(), "{what}");
                    let text = screen(&mut app, &mut terminal);
                    let Some(Modal::ReasonConfirm(popup)) = &app.modal else {
                        panic!("{what}\n{text}");
                    };
                    assert_eq!(popup.reason.as_str(), "spam", "{what}");
                    // All of it can be read, and what was typed, too.
                    let words: Vec<&str> = text.split([' ', '\n', '│', '"']).collect();
                    let missing = why.split(' ').find(|word| !words.contains(word));
                    assert_eq!(missing, None, "{what}\n{text}");
                    find(&text, "spam");
                    assert!(text.contains("[Cancel]"), "{what}\n{text}");

                    app.on_matrix(MatrixEvent::LoggedIn {
                        user_id: ALICE.into(),
                    });
                    app.on_matrix(room_a(all.clone()));
                    drain_cmds(&mut commands);
                    app.on_event(key(KeyCode::Enter));
                    assert!(app.modal.is_none(), "{what}");
                    let sent = drain_cmds(&mut commands);
                    let sent = match sent.as_slice() {
                        [MatrixCmd::Manage(command)] => format!("{command:?}"),
                        [
                            MatrixCmd::Redact {
                                reason: Some(reason),
                                ..
                            },
                        ] => format!("Redact(reason: {})", reason == "spam"),
                        _ => panic!("{what}: {sent:?}"),
                    };
                    assert_eq!(sent, format!("{sends}(reason: true)"), "{what}");
                }
            }
        }
    }

    /// Our own message can be deleted without any right in the room.
    #[test]
    fn a_reason_for_deleting_our_own_message_needs_no_permission() {
        for levels_known in [false, true] {
            let (mut app, _, mut commands) = connected();
            app.on_matrix(MatrixEvent::RoomPower {
                room_id: ROOM_A.into(),
                power: RoomPower {
                    levels_known,
                    ..power(false, false, false, false, false)
                },
            });
            app.open_modal(Modal::ReasonConfirm(deletion(ROOM_A.into(), true)));
            drain_cmds(&mut commands);
            app.on_event(key(KeyCode::Enter));
            assert!(app.modal.is_none(), "{levels_known}");
            let sent = drain_cmds(&mut commands);
            assert!(
                matches!(sent[..], [MatrixCmd::Redact { .. }]),
                "{levels_known}: {sent:?}"
            );
        }
    }

    /// A refusal that is longer than the room for it is shown where there is more of it, below
    /// the field or above, and "…" says that it goes on. Nothing is left beside it of what
    /// stood there.
    #[test]
    fn a_long_refusal_is_shown_as_far_as_there_is_room() {
        let long = ["Bob Baumeister"; 24].join(" ");
        let accents = ["Bo\u{301}b\u{301} Ba\u{301}u\u{301}me\u{301}i\u{301}ster"; 24].join(" ");
        for name in ["bob", &long, &accents] {
            // How many lines a long one gets: all but those of the field and the buttons. In the
            // first window it is whole.
            for (size, room) in [
                ((80, 24), 8),
                ((41, 12), 7),
                ((41, 11), 6),
                ((41, 10), 5),
                ((36, 9), 4),
                ((30, 7), 2),
            ] {
                let (mut app, _, _commands) = connected();
                let mut terminal = Terminal::new(TestBackend::new(size.0, size.1)).unwrap();
                app.on_matrix(MatrixEvent::RoomPower {
                    room_id: ROOM_A.into(),
                    power: power(false, false, false, false, false),
                });
                let popup = ReasonConfirmPopup::ban(ROOM_A.into(), BOB.into(), name.into());
                app.open_modal(Modal::ReasonConfirm(popup));
                type_text(&mut app, "spam");
                app.on_event(key(KeyCode::Enter));
                let text = screen(&mut app, &mut terminal);
                let Some(Modal::ReasonConfirm(popup)) = &app.modal else {
                    panic!("{size:?}\n{text}");
                };
                let why = popup.error.clone().expect("it is refused");

                // Inside the window, from its first line down to the buttons.
                let field = HitId::InputLabel(InputTarget::ReasonConfirm);
                let field = app.hits.rect_of(field).expect("the field is drawn");
                let lines = field.y.saturating_sub(3)..find(&text, "[Cancel]").1;
                let error = app.theme.style(crate::theme::Role::Error).fg;
                let buffer = terminal.backend().buffer();
                let what = format!("{size:?} {}\n{text}", name.len());
                let (mut rows, mut shown) = (0, String::new());
                for y in lines {
                    let row = (field.x..field.right()).map(|x| &buffer[(x, y)]);
                    let (red, beside): (Vec<_>, Vec<_>) =
                        row.partition(|cell| Some(cell.fg) == error);
                    if !red.is_empty() {
                        assert!(beside.iter().all(|cell| cell.symbol() == " "), "{what}");
                        rows += 1;
                        shown.extend(red.iter().map(|cell| cell.symbol()));
                    }
                }
                assert!(name == "bob" || rows == room, "{rows} rows: {what}");
                let shown = shown.replace(' ', "");
                let why = why.replace(' ', "");
                match shown.strip_suffix('…') {
                    Some(start) => {
                        assert!(why.starts_with(start) && start != why, "{what}");
                        assert_ne!(size, (80, 24), "{what}");
                        assert_ne!(name, "bob", "{what}");
                    }
                    None => assert_eq!(shown, why, "{what}"),
                }
                find(&text, "spam");
            }
        }
    }

    /// What the window says is gone with the next key.
    #[test]
    fn a_reason_for_a_deletion_waits_for_the_connection() {
        let (mut app, mut terminal, mut commands) = connected();
        app.open_redact_confirm(1);
        type_text(&mut app, "wrong roo");
        app.on_matrix(MatrixEvent::SessionRestarting);
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Enter));
        find(&screen(&mut app, &mut terminal), NOT_CONNECTED);
        type_text(&mut app, "m");
        assert!(!screen(&mut app, &mut terminal).contains("Not connected; try"));
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: ALICE.into(),
        });
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(
            matches!(
                sent.as_slice(),
                [MatrixCmd::Redact { reason: Some(reason), .. }] if reason == "wrong room"
            ),
            "{sent:?}"
        );
        assert!(app.modal.is_none());
    }

    /// In the words of the commands, whoever the message is from.
    #[test]
    fn a_ban_from_a_message_is_refused_with_the_reason() {
        let (mut app, _terminal, mut commands) = connected();
        drain_cmds(&mut commands);
        let mut told = |message: usize, power: RoomPower| {
            app.on_matrix(MatrixEvent::RoomPower {
                room_id: ROOM_A.into(),
                power,
            });
            app.toast = None;
            app.open_ban_confirm_from_message(message);
            assert!(app.modal.is_none());
            app.toast.as_ref().map(|toast| toast.0.clone())
        };
        let may_not = power(false, false, false, false, false);
        let why = "You are not allowed to ban bob here";
        assert_eq!(told(0, may_not.clone()).as_deref(), Some(why));
        let not_yet = RoomPower {
            levels_known: false,
            ..may_not
        };
        let why = crate::manage::PERMISSIONS_NOT_YET;
        assert_eq!(told(0, not_yet).as_deref(), Some(why));
        let may = power(true, true, true, true, true);
        assert_eq!(told(1, may).as_deref(), Some("You cannot ban yourself"));
        assert!(drain_cmds(&mut commands).is_empty());
    }

    #[test]
    fn room_info_ban_unban_role_chooser_and_message_menu_ban() {
        let (mut app, mut terminal, mut commands) = connected();
        app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM_A.into(),
            power: power(false, true, true, false, true),
        });
        drain_cmds(&mut commands);

        // Message menu offers "Ban user…" for bob and opens ReasonConfirmPopup::ban.
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        assert!(menu_labels(&app).contains(&"Ban user…"));
        let text = screen(&mut app, &mut terminal);
        let (col, row) = find(&text, "Ban user…");
        app.on_event(click(col, row));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Ban user");
        type_text(&mut app, "harassment");
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban {
                room_id,
                user_id,
                reason: Some(r),
                ..
            })] if room_id == ROOM_A && user_id == BOB && r == "harassment"
        ));

        // Open Room Info with alice (sole admin), bob (default, bannable, role_editable), carol (mod, not bannable), eve (banned, unbannable).
        app.on_event(key(KeyCode::F(4)));
        drain_cmds(&mut commands);
        app.on_matrix(MatrixEvent::Manage(ManageEvent::Info {
            room_id: ROOM_A.into(),
            result: Ok(Box::new(RoomDetails {
                name: "Rats".into(),
                topic: "Topic".into(),
                joined: 3,
                invited: 0,
                own_power_level: 100,
                own_is_creator: false,
                admin_count: 1,
                members: vec![
                    RoomMember {
                        user_id: ALICE.into(),
                        name: "alice".into(),
                        role: MemberRole::Admin,
                        power_level: 100,
                        own: true,
                        role_editable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: CAROL.into(),
                        name: "carol".into(),
                        role: MemberRole::Moderator,
                        power_level: 75,
                        own: false,
                        removable: false,
                        bannable: false,
                        role_editable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: BOB.into(),
                        name: "bob".into(),
                        role: MemberRole::User,
                        power_level: 0,
                        own: false,
                        removable: true,
                        bannable: true,
                        role_editable: true,
                        ..RoomMember::default()
                    },
                    RoomMember {
                        user_id: "@eve:example.org".into(),
                        name: "eve".into(),
                        role: MemberRole::User,
                        power_level: 0,
                        banned: true,
                        unbannable: true,
                        ..RoomMember::default()
                    },
                ],
                ..RoomDetails::default()
            })),
        }));

        // Verify custom power level `75` and `Banned` section render cleanly (`unban` pill shows once selected).
        let text = screen(&mut app, &mut terminal);
        find(&text, "75");
        find(&text, "Banned");
        find(&text, "banned");

        // Filter to carol (not bannable): Alt-B shows an error and does not open BanPrompt.
        type_text(&mut app, "carol");
        app.on_event(key_mod(KeyCode::Char('b'), KeyModifiers::ALT));
        let text = screen(&mut app, &mut terminal);
        find(&text, "not allowed to ban");

        // Switch filter to bob: Alt-B opens inline BanPrompt, Esc closes prompt while staying in RoomInfo.
        for _ in 0..5 {
            app.on_event(key(KeyCode::Backspace));
        }
        type_text(&mut app, "bob");
        app.on_event(key_mod(KeyCode::Char('b'), KeyModifiers::ALT));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Ban bob");
        app.on_event(key(KeyCode::Esc));
        assert!(matches!(app.modal, Some(Modal::RoomInfo(_))));
        app.on_event(key_mod(KeyCode::Char('b'), KeyModifiers::ALT));
        type_text(&mut app, "flooding");
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Ban { room_id, user_id, reason: Some(r), .. })]
                if room_id == ROOM_A && user_id == BOB && r == "flooding"
        ));
        app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
            request: app.manage.requests_for_test(),
            room_id: ROOM_A.into(),
            change: Change::Ban,
            result: Ok(()),
        }));

        // RoleChooser on alice (sole admin): demoting self to Moderator requires a second Enter confirm.
        for _ in 0..3 {
            app.on_event(key(KeyCode::Backspace));
        }
        type_text(&mut app, "alice");
        app.on_event(key_mod(KeyCode::Char('r'), KeyModifiers::ALT));
        let text = screen(&mut app, &mut terminal);
        find(&text, "Change role for alice");
        app.on_event(key(KeyCode::Down));
        app.on_event(key(KeyCode::Enter));
        assert!(drain_cmds(&mut commands).is_empty());
        let text = screen(&mut app, &mut terminal);
        find(&text, "Last admin!");
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::SetRole { room_id, user_id, level: 50, .. })]
                if room_id == ROOM_A && user_id == ALICE
        ));
        app.on_matrix(MatrixEvent::Manage(ManageEvent::StepDone {
            request: app.manage.requests_for_test(),
            room_id: ROOM_A.into(),
            change: Change::SetRole,
            result: Ok(()),
        }));

        // Filter to banned eve: `unban` pill shows on the selected row, Del twice triggers ManageCmd::Unban.
        for _ in 0..5 {
            app.on_event(key(KeyCode::Backspace));
        }
        type_text(&mut app, "eve");
        let text = screen(&mut app, &mut terminal);
        find(&text, "unban");
        app.on_event(key(KeyCode::Delete));
        assert!(drain_cmds(&mut commands).is_empty());
        app.is_seen();
        app.on_event(key(KeyCode::Delete));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Manage(ManageCmd::Unban { room_id, user_id, reason: None, .. })]
                if room_id == ROOM_A && user_id == "@eve:example.org"
        ));
    }

    /// Of very many the worker sends the newest ones, and says that there are more.
    #[test]
    fn the_newest_pinned_messages_are_listed_with_the_word_that_there_are_more() {
        let (mut app, _terminal, _commands) = connected();
        app.perform(Action::OpenPinned);
        let item = |n: usize| crate::model::PinnedMessage {
            event_id: format!("${n}:example.org"),
            sender: "bob".into(),
            sender_id: Some(BOB.into()),
            day: "Today".into(),
            date: None,
            time: "12:00".into(),
            snippet: format!("message {n}."),
            redacted: false,
            undecryptable: false,
            ignored: false,
        };
        app.on_matrix(MatrixEvent::PinnedList {
            room_id: ROOM_A.into(),
            items: (0..50).map(item).collect(),
            error: Some("Showing newest 50 of 60 pinned messages.".into()),
        });
        for (width, height) in [(100, 30), (60, 10), (24, 9)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for (code, highlighted) in
                [(KeyCode::Home, "message 0."), (KeyCode::End, "message 49.")]
            {
                app.on_event(key(code));
                let text = screen(&mut app, &mut terminal);
                find(&text, highlighted);
                find(&text, "Showing newest 50");
            }
        }
    }

    #[test]
    fn pins_permissions_badge_popup_jump_unpin_redacted_ignored_and_unread_line() {
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);

        // Place ReadMarker first so we can verify PinnedEvents leaves it intact.
        app.unread.settle_immediately();
        app.begin_unread_line();
        app.on_matrix(MatrixEvent::Timeline {
            room_id: ROOM_A.into(),
            generation: app.generation,
            messages: vec![
                Message {
                    id: "marker".into(),
                    kind: MsgKind::ReadMarker,
                    ..Message::default()
                },
                sample_msg("e1", "bob", BOB, "important note", false),
            ],
            reached_start: false,
            detached: None,
        });

        // Without can_pin: menu has no "Pin", Del/u in PinnedPopup does not emit Pin.
        app.perform(Action::SelectOlder);
        app.perform(Action::ContextMenu);
        assert!(!menu_labels(&app).contains(&"Pin"));
        app.on_event(key(KeyCode::Esc));

        // Grant pin permission and press PinMessage.
        app.on_matrix(MatrixEvent::RoomPower {
            room_id: ROOM_A.into(),
            power: power(false, false, false, true, false),
        });
        app.perform(Action::PinMessage);
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Pin { room_id, event_id, pinned: true }]
                if room_id == ROOM_A && event_id == "$e1:example.org"
        ));

        // Receive PinnedEvents: timeline shows "(pinned)" and ReadMarker stays intact.
        app.on_matrix(MatrixEvent::PinnedEvents {
            room_id: ROOM_A.into(),
            ids: vec!["$e1:example.org".into()],
        });
        assert!(app.messages().iter().any(|m| m.kind == MsgKind::ReadMarker));
        assert!(app.messages()[1].pinned);
        let text = screen(&mut app, &mut terminal);
        find(&text, "(pinned)");

        // Press P (`Action::OpenPinned`) -> opens PinnedPopup and requests FetchPinned.
        app.perform(Action::OpenPinned);
        assert!(matches!(app.modal, Some(Modal::Pinned(_))));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::FetchPinned { room_id }] if room_id == ROOM_A
        ));

        // Populate PinnedList with normal pin, ignored-sender pin, and unloaded deleted pin.
        app.on_matrix(MatrixEvent::IgnoredUsers(vec![CAROL.into()]));
        app.on_matrix(MatrixEvent::PinnedList {
            room_id: ROOM_A.into(),
            items: vec![
                crate::model::PinnedMessage {
                    event_id: "$e1:example.org".into(),
                    sender: "bob".into(),
                    sender_id: Some(BOB.into()),
                    day: "Today".into(),
                    date: None,
                    time: "12:00".into(),
                    snippet: "important note".into(),
                    redacted: false,
                    undecryptable: false,
                    ignored: false,
                },
                crate::model::PinnedMessage {
                    event_id: "$ignored:example.org".into(),
                    sender: "carol".into(),
                    sender_id: Some(CAROL.into()),
                    day: "Today".into(),
                    date: None,
                    time: "12:01".into(),
                    snippet: "noise from carol".into(),
                    redacted: false,
                    undecryptable: false,
                    ignored: false,
                },
                crate::model::PinnedMessage {
                    event_id: "$old_del:example.org".into(),
                    sender: "bob".into(),
                    sender_id: Some(BOB.into()),
                    day: "Yesterday".into(),
                    date: None,
                    time: "09:00".into(),
                    snippet: String::new(),
                    redacted: true,
                    undecryptable: false,
                    ignored: false,
                },
            ],
            error: None,
        });
        let text = screen(&mut app, &mut terminal);
        assert!(!text.contains("noise from carol"));
        assert!(!text.contains("carol"));
        find(&text, "Message from an ignored user");
        find(&text, "important note");
        find(&text, "[message deleted]");

        // Enter on loaded e1 jumps directly without OpenEvent; Enter on unloaded event requests OpenEvent.
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        assert_eq!(app.timeline.selected, Some(1));
        assert!(drain_cmds(&mut commands).is_empty());

        app.perform(Action::OpenPinned);
        app.on_matrix(MatrixEvent::PinnedList {
            room_id: ROOM_A.into(),
            items: vec![crate::model::PinnedMessage {
                event_id: "$remote:example.org".into(),
                sender: "bob".into(),
                sender_id: Some(BOB.into()),
                day: "Yesterday".into(),
                date: None,
                time: "09:00".into(),
                snippet: "far away".into(),
                redacted: false,
                undecryptable: false,
                ignored: false,
            }],
            error: None,
        });
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Char('u')));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Pin { room_id, event_id, pinned: false }]
                if room_id == ROOM_A && event_id == "$remote:example.org"
        ));

        app.perform(Action::OpenPinned);
        app.on_matrix(MatrixEvent::PinnedList {
            room_id: ROOM_A.into(),
            items: vec![crate::model::PinnedMessage {
                event_id: "$remote:example.org".into(),
                sender: "bob".into(),
                sender_id: Some(BOB.into()),
                day: "Yesterday".into(),
                date: None,
                time: "09:00".into(),
                snippet: "far away".into(),
                redacted: false,
                undecryptable: false,
                ignored: false,
            }],
            error: None,
        });
        drain_cmds(&mut commands);
        app.on_event(key(KeyCode::Enter));
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::OpenEvent { room_id, event_id, thread_root: None, .. }]
                if room_id == ROOM_A && event_id == "$remote:example.org"
        ));
    }

    #[test]
    fn a_pin_that_comes_or_goes_is_drawn_at_once() {
        let (mut app, mut terminal, _commands) = connected();
        assert!(!screen(&mut app, &mut terminal).contains("(pinned)"));
        for (ids, shown) in [(vec!["$e1:example.org".to_owned()], true), (vec![], false)] {
            app.on_matrix(MatrixEvent::PinnedEvents {
                room_id: ROOM_A.into(),
                ids,
            });
            let text = screen(&mut app, &mut terminal);
            assert_eq!(text.contains("(pinned)"), shown);
            assert_eq!(ui::outdated_row(&app), None);
        }
    }

    #[test]
    fn a_pin_of_the_demo_is_drawn_at_once() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        let room = app.room_id().unwrap();
        let message = app.messages().last().unwrap().id.clone();
        for pinned in [true, false, true] {
            app.apply_demo_pin(&room, &message, pinned);
            screen(&mut app, &mut terminal);
            assert_eq!(app.messages().last().unwrap().pinned, pinned);
            assert_eq!(ui::outdated_row(&app), None);
        }
    }

    #[test]
    fn a_message_forwarded_into_the_open_room_of_the_demo_is_drawn_at_once() {
        let mut app = App::demo();
        let mut terminal = Terminal::new(TestBackend::new(100, 40)).unwrap();
        screen(&mut app, &mut terminal);
        let room = app.room_id().unwrap();
        let before = app.messages().len();
        let message = app
            .messages()
            .iter()
            .find(|message| App::can_forward_message(message))
            .unwrap();
        let target = ForwardTarget {
            from_room_id: room.clone(),
            event_id: message.id.clone(),
            preview: String::new(),
        };

        app.forward_to_room(target, room);
        assert_eq!(app.messages().len(), before + 1);
        screen(&mut app, &mut terminal);
        assert_eq!(ui::outdated_row(&app), None);
    }

    #[test]
    fn forward_guards_picker_execution_and_toast_open_from_filtered_or_thread_view() {
        let (mut app, mut terminal, mut commands) = connected();
        drain_cmds(&mut commands);

        // Undecryptable, redacted, unsent, and system messages cannot be forwarded.
        let mut utd = sample_msg("u", "bob", BOB, "", false);
        utd.kind = MsgKind::Undecryptable;
        let mut unsent = sample_msg("s", "alice", ALICE, "pending", true);
        unsent.state = SendState::Sending;
        let mut sys = sample_msg("y", "", "", "bob joined", false);
        sys.kind = MsgKind::System;
        assert!(!App::can_forward_message(&utd));
        assert!(!App::can_forward_message(&unsent));
        assert!(!App::can_forward_message(&sys));

        // Select bob's message and open forward picker.
        app.perform(Action::SelectOlder);
        app.perform(Action::SelectOlder);
        app.perform(Action::ForwardMessage);
        let text = screen(&mut app, &mut terminal);
        find(&text, "Design");
        type_text(&mut app, "Design");
        app.on_event(key(KeyCode::Enter));
        assert!(app.modal.is_none());
        let sent = drain_cmds(&mut commands);
        assert!(matches!(
            sent.as_slice(),
            [MatrixCmd::Forward {
                from_room_id,
                event_id,
                to_room_id,
                number: None,
            }] if from_room_id == ROOM_A && event_id == "$e1:example.org" && to_room_id == ROOM_B
        ));

        // Put user in a Space filter where ROOM_B isn't listed and open a thread before clicking Open ->.
        app.spaces = vec![crate::matrix::SpaceSummary {
            id: "!space:example.org".into(),
            name: "Space".into(),
            level: 0,
            rooms: vec![ROOM_A.into()],
            ..Default::default()
        }];
        app.select_space(Some(0));
        app.composer.set_text("room words");
        let room_messages: Vec<String> = app.messages().iter().map(|m| m.id.clone()).collect();
        app.open_thread(0);
        assert!(app.threads.open.is_some());
        app.composer.set_text("thread words");

        app.on_matrix(MatrixEvent::ForwardResult {
            to_room_id: ROOM_B.into(),
            to_room_name: "Design".into(),
            result: Ok(()),
        });
        let text = screen(&mut app, &mut terminal);
        find(&text, "Forwarded to Design");
        let (col, row) = find(&text, "Open →");
        app.on_event(click(col, row));

        assert_eq!(app.rooms[app.active].id, ROOM_B);
        assert!(app.space.is_none());
        assert!(app.threads.open.is_none());
        // The thread was left as any room change leaves it: its room has its own
        // messages and draft back (the thread's draft waits with the thread).
        let rats = app.rooms.iter().find(|room| room.id == ROOM_A).unwrap();
        let ids: Vec<String> = rats.messages.iter().map(|m| m.id.clone()).collect();
        assert_eq!(ids, room_messages);
        assert_eq!(rats.draft, "room words");
    }

    #[test]
    fn demo_redact_with_reason_remaps_and_cancels_compose_mode() {
        use crate::app::ComposeMode;

        let mut app = App::demo();
        app.rooms[app.active].power.can_redact_other = true;
        app.rooms[app.active].messages = vec![
            sample_msg("e0", "bob", BOB, "first", false),
            sample_msg("e1", "bob", BOB, "second", false),
            sample_msg("e2", "alice", ALICE, "mine", true),
        ];

        // Editing index 2 while redacting index 0 shifts Edit(2) -> Edit(1).
        app.composer.set_text("my draft");
        app.timeline.selected = Some(2);
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Edit(2));
        app.open_redact_confirm(0);
        app.submit_reason_confirm();
        assert_eq!(app.compose_mode, ComposeMode::Edit(1));
        assert_eq!(app.messages()[1].id, "e2");

        // Redacting the exact message being edited cancels Edit and restores the stashed draft.
        app.open_redact_confirm(1);
        app.submit_reason_confirm();
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "my draft");

        // Replying to index 0 while redacting index 0 cancels Reply.
        app.compose_mode = ComposeMode::Reply(0);
        app.open_redact_confirm(0);
        app.submit_reason_confirm();
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(app.messages().is_empty());
    }
}
