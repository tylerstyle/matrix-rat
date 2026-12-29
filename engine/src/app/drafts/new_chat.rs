//! The first message to somebody, written while the chat with them was still being made: it goes on
//! in the message box of that chat once it is there.
//!
//! What becomes of it before there is a chat is in `app/begun.rs`.

use super::unseen::Unseen;
use crate::app::{App, ComposeMode};

impl App {
    /// The first message to somebody, begun while the chat was being made: it goes into the
    /// message box of that chat, which is open now, with the caret where it was. Unsent, and
    /// after what waits there. False if the box holds a message that is being changed: the
    /// new one waits behind that, and nothing of it is typed into the other.
    pub(in crate::app) fn go_on_in_chat(&mut self, text: &str, cursor: usize) -> bool {
        // An Enter too many is no message.
        let text = if text.trim().is_empty() { "" } else { text };
        // What the chat has is looked at first, so that what comes counts as written now.
        self.note_draft();
        let editing = matches!(self.compose_mode, ComposeMode::Edit(_));
        if text.is_empty() {
            return !editing;
        }
        self.end_command();
        if editing {
            let stash = self.edit_stash.take().unwrap_or_default();
            self.edit_stash = Some(if stash.trim().is_empty() {
                text.to_owned()
            } else {
                // The user sees the two together only after the change, as below.
                self.anchor_edit_stash_marks(&stash, 0);
                let both = format!("{stash}\n\n{text}");
                self.drafts.unseen = self.draft_scope().map(|scope| Unseen {
                    scope,
                    text: stash,
                    stored: 0,
                    shown: None,
                    reply: false,
                });
                both
            });
            self.show_toast("Your new message waits until the change is done");
        } else {
            let scope = self.attach_scope();
            if let Some((room_id, _)) = &scope {
                self.save_room_marks(room_id);
            }
            let draft = self.composer.take();
            self.clear_completion_marks();
            self.composer.set_text_with_cursor(text, cursor);
            if let Some(scope) = scope {
                // (One in the store may be on its way: `on_stored_draft`.)
                if !draft.trim().is_empty() {
                    // (Taken first: what is begun may start with the same words.)
                    let before = self.drafts.unseen.take();
                    let before =
                        before.filter(|it| it.scope == scope && draft.starts_with(&it.text));
                    let as_stored = self.drafts.stored.get(&scope) == Some(&draft)
                        && !self.drafts.sent_by_us.contains_key(&scope);
                    let (stored, reply) = match before {
                        Some(unseen) => (unseen.stored, unseen.reply),
                        None if as_stored => (draft.len(), false),
                        None => (0, false),
                    };
                    self.merge_saved_draft(&scope, &draft, true);
                    if let Some(unseen) = &mut self.drafts.unseen {
                        let replies = matches!(self.compose_mode, ComposeMode::Reply(_));
                        unseen.reply = reply || replies;
                        unseen.stored = stored;
                    }
                }
            }
            self.sync_completion();
        }
        self.note_draft();
        self.dirty = true;
        !editing
    }
}
