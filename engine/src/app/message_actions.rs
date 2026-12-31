//! What can be done with the selected message in one step: react to it, delete it, and see whether
//! something of it could not be sent, to try again or to discard. Answering and changing a
//! message are in `composer.rs`; its menu is in `menu.rs`, forwarding and pinning in
//! `moderation.rs`.

use super::App;
use super::composer::ComposeMode;
use crate::action::Pane;
use crate::matrix::MatrixCmd;
use crate::model::{Message, MsgKind, Reaction, SendState};

impl App {
    /// Whether something of the selected message could not be sent: the message itself
    /// (one of ours), or a change of ours to it (an edit, a deletion, a reaction, a vote).
    pub(crate) fn selected_failed(&self) -> bool {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .is_some_and(Message::failed_any)
    }

    /// Whether the selected message is a send of ours whose file was lost
    /// ([`Message::send_lost`]): it can be discarded, not tried again.
    pub(crate) fn selected_lost(&self) -> bool {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .is_some_and(|message| message.send_lost)
    }

    /// Which change of ours to the selected message could not be sent, if it is on the
    /// server (what Del throws away, see [`Message::failed_change`]). Of what is shown:
    /// the open thread's messages while one is open.
    pub(crate) fn selected_failed_change(&self) -> Option<crate::model::FailedChange> {
        self.timeline
            .selected
            .and_then(|i| self.messages().get(i))
            .filter(|message| message.state == SendState::Sent)
            .and_then(Message::failed_change)
    }

    pub(super) fn toggle_reaction(&mut self, msg: usize, key: &str) {
        // A custom emoji goes by its address; its name goes along for other clients to
        // show where they do not know the picture. The key itself is sent as it is: an
        // own reaction is taken back by exactly its key.
        let address = key.trim();
        let shortcode = crate::matrix::is_valid_mxc(address)
            .then(|| self.emotes.catalog.shortcode_for_url(address))
            .flatten()
            .map(str::to_owned);
        self.toggle_reaction_named(msg, key, shortcode);
    }

    /// [`App::toggle_reaction`], with the `shortcode` a custom emoji was chosen by: two
    /// packs may name the same picture differently.
    pub(super) fn toggle_reaction_named(
        &mut self,
        msg: usize,
        key: &str,
        shortcode: Option<String>,
    ) {
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot react right now");
                return;
            }
            let item = self.messages().get(msg).and_then(|m| m.item.clone());
            if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                self.send_matrix(MatrixCmd::ToggleReaction {
                    room_id,
                    item,
                    key: key.to_owned(),
                    shortcode,
                });
            }
            return;
        }
        let Some(message) = self.messages_mut().and_then(|m| m.get_mut(msg)) else {
            return;
        };
        match message.reactions.iter().position(|r| r.key == key) {
            Some(at) => {
                let reaction = &mut message.reactions[at];
                if reaction.own {
                    reaction.own = false;
                    reaction.count -= 1;
                    if reaction.count == 0 {
                        message.reactions.remove(at);
                    }
                } else {
                    reaction.own = true;
                    reaction.count += 1;
                }
            }
            None => message.reactions.push(Reaction {
                key: key.to_owned(),
                count: 1,
                own: true,
                failed: false,
            }),
        }
    }

    pub(super) fn delete_message(&mut self, index: usize) {
        // A big file of ours on its way: cancelled, or discarded if it failed.
        if self.drop_big_upload_at(index) {
            return;
        }
        match self.messages().get(index) {
            None => return,
            // A change of ours that could not be sent is discarded, on anyone's message:
            // our reaction, or our deletion as a moderator, sits on someone else's.
            Some(message)
                if message.state == SendState::Sent && message.failed_change().is_some() =>
            {
                let (item, is_edit) = (message.item.clone(), message.edit_error.is_some());
                let is_deletion = message.delete_error.is_some();
                if !self.is_demo() {
                    if !self.worker_live() {
                        self.show_toast("Not connected; cannot discard failed change right now");
                        return;
                    }
                    if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                        if is_edit {
                            self.edits.thrown_away(&item);
                        }
                        if is_deletion {
                            self.on_not_deleted(&item);
                        }
                        self.send_matrix(MatrixCmd::Discard { room_id, item });
                    }
                }
                return;
            }
            Some(message) if !message.own => {
                if self.room().is_some_and(|r| r.power.can_redact_other)
                    && message.state == SendState::Sent
                    && message.kind != MsgKind::Redacted
                    && !message.is_system_or_marker()
                {
                    self.open_redact_confirm(index);
                } else {
                    self.show_toast("You can only delete your own messages");
                }
                return;
            }
            Some(_) => {}
        }
        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot delete message right now");
                return;
            }
            // The timeline update that follows shows it as deleted.
            let item = self.messages().get(index).and_then(|m| m.item.clone());
            // One not sent (it failed, or waits in the send queue) is taken out of the
            // queue, and its text comes back as it would be typed again. Not a file's, a
            // picture's, a sticker's or a poll's: what is shown for them (a name, a
            // caption, the poll's question) is no message to write again.
            let back = self
                .messages()
                .get(index)
                .filter(|message| {
                    message.own
                        && message.state != SendState::Sent
                        && message.file.is_none()
                        && message.image.is_none()
                        && message.poll.is_none()
                        && !message.send_lost
                })
                .and_then(|message| crate::format::written_again(message.kind, &message.body));
            if let (Some(item), Some(room_id)) = (item, self.room_id()) {
                // Del again on it before the timeline shows it gone puts nothing back
                // a second time.
                let first = self.drafts.discard_once(&item);
                self.edits.is_deleted(&item);
                self.send_matrix(MatrixCmd::Redact {
                    room_id,
                    item,
                    reason: None,
                });
                if let Some(text) = back.filter(|_| first) {
                    self.put_discarded_back(&text);
                }
            }
            return;
        }
        self.remove_demo_message(index);
    }

    /// Drops the message at `index` from the demo list, keeping the selection and any
    /// pending reply or edit on the remaining messages.
    pub(crate) fn remove_demo_message(&mut self, index: usize) {
        if let Some(messages) = self.messages_mut() {
            messages.remove(index);
        }
        self.places_close_gap(index);
        // Keep a pending reply or edit pointing at the right message.
        self.compose_mode = match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) if i == index => {
                if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                    self.end_edit();
                }
                ComposeMode::Normal
            }
            ComposeMode::Reply(i) if i > index => ComposeMode::Reply(i - 1),
            ComposeMode::Edit(i) if i > index => ComposeMode::Edit(i - 1),
            other @ (ComposeMode::Normal | ComposeMode::Reply(_) | ComposeMode::Edit(_)) => other,
        };
        if self.messages().is_empty() {
            self.timeline.selected = None;
            self.set_focus(Pane::Composer);
        } else {
            self.timeline.selected = self
                .find_selectable(index, false)
                .or_else(|| self.find_selectable(index, true));
            self.timeline.reveal_selected = true;
            if self.timeline.selected.is_none() {
                self.set_focus(Pane::Composer);
            }
        }
    }
}

#[cfg(test)]
mod tests;
