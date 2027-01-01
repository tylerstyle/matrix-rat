//! The message box: sending what is in it, answering or changing a message with it, and telling
//! the room that somebody types. The text itself and its cursor are `composer.rs` beside `app.rs`;
//! drafts that outlive a restart are in `drafts.rs`, slash commands in `commands.rs`, and
//! attachments in `attach.rs`.

use std::time::Duration;

use ratatui::layout::Rect;

use super::{App, drafts};
use crate::format::Outgoing;
use crate::matrix::MatrixCmd;
use crate::model::{ItemRef, Message, MsgKind, OWN_NAME};
use crate::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposeMode {
    Normal,
    /// Replying to the message at this index.
    Reply(usize),
    /// Editing the message at this index.
    Edit(usize),
}

/// Where the composer's text was drawn, for mapping clicks to a cursor position.
#[derive(Debug, Default, Clone, Copy)]
pub struct ComposerView {
    pub area: Rect,
    pub width: usize,
    pub first_row: usize,
    pub cursor: Option<(u16, u16)>,
}

impl App {
    pub(super) fn send(&mut self) {
        // Nothing is sent from under a recording: it is ended first, on purpose.
        if self.recording_refuses_send() || self.edit_back_refuses_send() {
            return;
        }
        // Nor a stored draft that came into the composer in this very moment.
        match self.hold_unseen_draft() {
            drafts::Hold::Nothing => self.send_composer(),
            drafts::Hold::Enter => {}
            drafts::Hold::Draft(before) => {
                self.send_composer();
                self.undo_hold(*before);
            }
        }
    }

    /// Sends what is in the composer, or does what a command there says. If it cannot go it
    /// stays, and the user is told why.
    fn send_composer(&mut self) {
        // A room command does what it says (and waits while a message is edited).
        if self.room_command() {
            return;
        }
        // An `/upload` command attaches; with files waiting, Enter sends those. An
        // edit comes first: its text is a message, and files wait until it is done.
        if !matches!(self.compose_mode, ComposeMode::Edit(_))
            && (self.upload_command()
                || self.poll_command()
                || self.sticker_command()
                || self.send_attachments())
        {
            return;
        }
        let Some(room_id) = self.room().map(|room| room.id.clone()) else {
            return;
        };
        if self.composer.text().trim().is_empty() {
            return;
        }
        if let Some(hint) = self
            .room()
            .filter(|room| room.is_pending())
            .map(|room| room.kind.pending_hint())
        {
            self.show_toast(hint);
            return;
        }
        let outgoing = match self.format_outgoing(self.composer.text()) {
            // The draft stays, so a typo in a command is easy to fix.
            Outgoing::Rejected(reason) => return self.show_toast(reason),
            outgoing @ (Outgoing::Text { .. }
            | Outgoing::Emote { .. }
            | Outgoing::Notice { .. }) => outgoing,
        };

        if !self.is_demo() {
            if !self.worker_live() {
                self.show_toast("Not connected; your message is kept");
                return;
            }
            // Numbered, so that the answer finds its text: until the send queue holds
            // the message, the text stays the stored draft (`Self::draft_queued`).
            let send = self.drafts.next_send();
            let command = match self.compose_mode {
                ComposeMode::Normal => MatrixCmd::Send {
                    send,
                    room_id,
                    message: outgoing,
                    reply_to: None,
                },
                ComposeMode::Reply(i) => {
                    match self.messages().get(i).and_then(|m| m.item.clone()) {
                        Some(ItemRef::Event(event_id)) => MatrixCmd::Send {
                            send,
                            room_id,
                            message: outgoing,
                            reply_to: Some(event_id),
                        },
                        _ => return self.show_toast("That message has not been sent yet"),
                    }
                }
                ComposeMode::Edit(i) => match self.messages().get(i).and_then(|m| m.item.clone()) {
                    Some(item) => MatrixCmd::Edit {
                        send,
                        room_id,
                        item,
                        message: outgoing,
                    },
                    None => return self.show_toast("That message cannot be edited"),
                },
            };
            if matches!(&command, MatrixCmd::Edit { item, .. } if self.too_many_edits(item)) {
                return;
            }
            let mut handed = false;
            if matches!(command, MatrixCmd::Send { .. })
                && let Some(scope) = self.attach_scope()
            {
                let text = self.composer.text().to_owned();
                self.hand_draft(drafts::Hand::Text(send), scope, text);
                handed = true;
            }
            if let MatrixCmd::Edit { item, .. } = &command {
                self.hand_edit(send, item.clone());
            }
            self.composer.take();
            self.clear_completion_marks();
            if matches!(self.compose_mode, ComposeMode::Edit(_)) {
                // The draft that waited behind the edit is back, and still unsent.
                self.end_edit();
            } else if self.restore_aside_draft() {
                // The saved draft kept aside for a slash command is back, and still unsent.
                self.note_draft();
            } else {
                self.forget_sent_draft();
            }
            // Stored before it goes, if it is not yet (typed within the pause before a
            // draft is stored), as the caption of files is: until the send queue holds
            // it, it is the draft, above what is left. Before the send, so that the store
            // never has it after the send queue does.
            if handed {
                self.save_draft();
            }
            self.send_matrix(command);
            // Whoever writes in a room has read it.
            if let Some(open) = self.open_index() {
                self.clear_marked_unread(open);
            }
            self.compose_mode = ComposeMode::Normal;
            if self.timeline.detached {
                self.return_to_live();
            } else {
                self.timeline.scroll = 0;
            }
            return;
        }

        // Demo mode: everything happens locally.
        self.composer.take();
        self.clear_completion_marks();
        let mode = self.compose_mode;
        if matches!(mode, ComposeMode::Edit(_)) {
            self.end_edit();
        } else {
            self.restore_aside_draft();
        }
        self.compose_mode = ComposeMode::Normal;
        let (body, html, mentions, kind) = match outgoing {
            Outgoing::Emote {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Emote),
            Outgoing::Notice {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Notice),
            Outgoing::Text {
                plain,
                html,
                mentions,
            } => (plain, html, mentions, MsgKind::Text),
            Outgoing::Rejected(_) => return,
        };
        let mut message = Message {
            sender: OWN_NAME.to_owned(),
            time: "now".to_owned(),
            day: "Today".to_owned(),
            body,
            html,
            mentions,
            kind,
            own: true,
            ..Message::default()
        };
        match mode {
            ComposeMode::Edit(i) if i < self.messages().len() => {
                if let Some(target) = self.messages_mut().and_then(|m| m.get_mut(i)) {
                    target.body = message.body;
                    target.html = message.html;
                    target.mentions = message.mentions;
                    target.kind = message.kind;
                    target.edited = true;
                }
            }
            ComposeMode::Reply(i) if i < self.messages().len() => {
                let target = &self.messages()[i];
                // Named as the quote will be once the server has it (see `convert`).
                message.reply_to = Some((target.sender_name().into_owned(), target.body.clone()));
                self.push_message(message);
            }
            ComposeMode::Normal | ComposeMode::Reply(_) | ComposeMode::Edit(_) => {
                self.push_message(message)
            }
        }
        self.timeline.scroll = 0;
    }

    /// Keeps the room informed about whether we are typing. Called after every change
    /// to the draft; repeats the notice every few seconds while typing continues,
    /// because servers let it expire.
    pub(super) fn update_typing(&mut self) {
        const REPEAT: Duration = Duration::from_secs(4);
        let text = self.composer.text();
        // Commands are not messages, and nothing is typed "to" an invitation.
        let typing = self.typing_notices
            && self.worker_live()
            && !text.trim().is_empty()
            // Correcting an old message is not "typing a message".
            && !matches!(self.compose_mode, ComposeMode::Edit(_))
            && (!text.starts_with('/')
                || text.starts_with("//")
                || text.starts_with("/me ")
                || text.starts_with("/notice "))
            && self
                .room()
                .is_some_and(|room| !room.is_pending());
        let due = self.typing_sent.is_none_or(|sent| sent.elapsed() >= REPEAT);
        // Typed by the input being handled, in the same conversation: others see
        // "typing" only while the user types.
        let typed = self.typing_from.is_some_and(|(place, text)| {
            let (place_now, text_now) = self.composer_mark();
            place == place_now && text != text_now
        });
        let Some(room_id) = self.room_id() else {
            return;
        };
        if typing && typed && due {
            self.typing_sent = Some(Instant::now());
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: true,
            });
        } else if !typing && self.typing_sent.take().is_some() {
            self.send_matrix(MatrixCmd::Typing {
                room_id,
                typing: false,
            });
        }
    }

    /// Where the composer writes (the conversation, and whether it edits a message) and
    /// what it holds, each as a number: what changes the second but not the first between
    /// two looks was typed (or put back, which says so: `typing_from`).
    pub(super) fn composer_mark(&self) -> (u64, u64) {
        use std::hash::{Hash, Hasher};
        let mut place = std::hash::DefaultHasher::new();
        self.attach_scope().hash(&mut place);
        matches!(self.compose_mode, ComposeMode::Edit(_)).hash(&mut place);
        let mut text = std::hash::DefaultHasher::new();
        self.composer.text().hash(&mut text);
        (place.finish(), text.finish())
    }

    /// The timeline id of the message a pending reply or edit points at, before the list
    /// is replaced.
    pub(super) fn compose_target_id(&self) -> Option<String> {
        match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) => {
                self.messages().get(i).map(|m| m.id.clone())
            }
            ComposeMode::Normal => None,
        }
    }

    /// The stable identity (event or local transaction id) of the message a pending reply
    /// or edit points at, if it has one.
    pub(crate) fn compose_target_item(&self) -> Option<ItemRef> {
        match self.compose_mode {
            ComposeMode::Reply(i) | ComposeMode::Edit(i) => {
                self.messages().get(i).and_then(|m| m.item.clone())
            }
            ComposeMode::Normal => None,
        }
    }

    /// Keeps a pending reply or edit on the message with `item` after switching to
    /// another timeline, or cancels it if that message is not shown (or had no identity).
    pub(crate) fn remap_compose_mode_by_item(&mut self, item: Option<&ItemRef>) {
        let compose_at = item.and_then(|wanted| {
            self.messages()
                .iter()
                .position(|m| m.item.as_ref() == Some(wanted))
        });
        self.apply_remapped_compose(compose_at);
    }

    pub(super) fn apply_remapped_compose(&mut self, compose_at: Option<usize>) {
        self.compose_mode = match (self.compose_mode, compose_at) {
            (ComposeMode::Reply(_), Some(i)) => ComposeMode::Reply(i),
            (ComposeMode::Edit(_), Some(i)) => ComposeMode::Edit(i),
            (ComposeMode::Edit(_), None) => {
                // The message being edited is gone; its text must not be sent as new.
                self.end_edit();
                self.show_toast("Edit cancelled: that message is no longer shown");
                ComposeMode::Normal
            }
            (ComposeMode::Reply(_), None) => {
                self.show_toast("Reply cancelled: that message is no longer shown");
                ComposeMode::Normal
            }
            (ComposeMode::Normal, _) => ComposeMode::Normal,
        };
    }

    /// The user's own latest message that can be edited, if the composer is free for
    /// it: empty, and neither answering nor editing. This is what `Action::EditLast`
    /// edits; it has no key unless the user gave it one.
    pub(crate) fn last_editable(&self) -> Option<usize> {
        if !self.composer.is_empty() || self.compose_mode != ComposeMode::Normal {
            return None;
        }
        let last = self.messages().iter().rposition(Message::editable)?;
        // One that could not be sent (or a change to it) wants sending again or
        // discarding first, which is offered on the message itself; an older one is not
        // "the last". What is tried again by itself waits like any other.
        (!self.messages()[last].failed_for_good()).then_some(last)
    }

    /// Starts editing the message at `index` with its text in the composer.
    pub(super) fn edit_message(&mut self, index: usize) {
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if message.poll.is_some() {
            self.open_poll_edit(index);
            return;
        }
        // An action stays an action, and a notice stays a notice, when edited.
        let text = match message.kind {
            MsgKind::Emote => format!("/me {}", message.body),
            MsgKind::Notice => format!("/notice {}", message.body),
            MsgKind::Text
            | MsgKind::System
            | MsgKind::Redacted
            | MsgKind::Undecryptable
            | MsgKind::ReadMarker => message.body.clone(),
        };
        self.begin_edit(index, &text);
    }

    /// Starts editing: the unsent draft is put aside and comes back afterwards.
    pub(super) fn begin_edit(&mut self, index: usize, text: &str) {
        let marks = self
            .messages()
            .get(index)
            .map(|msg| {
                let marks =
                    crate::complete::marks_from_message(msg.html.as_deref(), msg.mentions.as_ref());
                let had = msg
                    .mentions
                    .as_ref()
                    .is_some_and(|m| !m.user_ids.is_empty() || m.room);
                (marks, had)
            })
            .unwrap_or_default();
        self.edit_in_composer(index, text, marks);
        self.write_in_box();
    }

    /// Puts `text` into the composer as a change of the message at `index`, with whom it
    /// mentions, and whether that message mentioned somebody.
    pub(super) fn edit_in_composer(
        &mut self,
        index: usize,
        text: &str,
        (marks, had_mentions): (Vec<crate::complete::MentionMark>, bool),
    ) {
        let already_editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        if !already_editing {
            self.edit_stash = Some(self.composer.take());
        }
        self.stash_marks_for_edit(marks, had_mentions, already_editing);
        self.composer.set_text(text);
        self.compose_mode = ComposeMode::Edit(index);
    }

    /// Ends an edit (sent, cancelled or impossible) and brings the draft back.
    pub(super) fn end_edit(&mut self) {
        let draft = self.edit_stash.take().unwrap_or_default();
        self.composer.set_text(&draft);
        self.restore_marks_after_edit();
        self.compose_mode = ComposeMode::Normal;
    }

    pub(super) fn push_message(&mut self, message: Message) {
        if let Some(messages) = self.messages_mut() {
            messages.push(message);
        }
    }

    /// Before the open conversation is left, for another one or for none: an edit is given up,
    /// as it belongs to the messages there, and the unsent text goes to the store while it
    /// still is the open draft. A draft kept aside for a command that has become plain text, or
    /// was deleted, is in the composer again after that, with its marks: else it would be
    /// hidden there at the return. One whose command is still typed stays aside.
    pub(super) fn settle_draft(&mut self) {
        // What opens instead is there to be read first.
        self.writing = false;
        self.cancel_compose();
        self.reclaim_aside_if_plain();
        self.save_draft();
        if self.composer.text().trim().is_empty() {
            self.restore_aside_draft();
        }
    }

    pub(super) fn cancel_compose(&mut self) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.end_edit();
        }
        self.compose_mode = ComposeMode::Normal;
    }

    /// Empties the draft, with what is attached to it; while an earlier message is
    /// edited, gives up the edit instead. False if there was nothing.
    pub(super) fn clear_draft(&mut self) -> bool {
        // The draft put aside for the edit comes back as it was, with the files
        // waiting with it (a video being converted, a voice message).
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.composer.take();
            self.clear_completion_marks();
            self.cancel_compose();
            return true;
        }
        let waits = self.unseen_draft_in_caption().map(str::to_owned);
        // What is attached goes with the draft.
        let had_files = self.clear_attachments();
        // Also with nothing typed: a reply or an edit that was begun is given up (an
        // edit emptied by hand would otherwise have no way out by this key).
        let composing = self.compose_mode != ComposeMode::Normal;
        if !self.composer.is_empty() || composing {
            // A stored draft that came above it in this very moment was not meant.
            let unseen = self.unseen_draft_in_composer().map(str::to_owned);
            let unseen = unseen.or(waits);
            let marks = self.take_marks_of_unseen(unseen.as_ref().map_or(0, String::len));
            self.composer.take();
            self.clear_completion_marks();
            self.cancel_compose();
            if let Some(draft) = unseen {
                self.composer.set_text(&draft);
                self.complete.marks = marks;
            }
            return true;
        }
        had_files
    }
}

#[cfg(test)]
mod tests;
