//! Changes of our messages, from Enter until the worker has put them into the send queue. One that
//! was not sent comes back as what it was: a change of that message, never a new one. It goes into
//! the message box once its conversation is open, the message is shown and the box is free. Until
//! then it is kept here, for as long as the session lasts.

use std::collections::BTreeMap;
use std::time::Duration;

use super::attach::Scope;
use super::typed::Input;
use super::{App, ComposeMode};
use crate::complete::MentionMark;
use crate::model::{ItemRef, Message, MsgKind};
use crate::time::Instant;

/// How many that were not sent are kept at most. The oldest goes then.
const MOST_KEPT: usize = 20;
/// So long after the last key a change comes back into the box by itself: somebody who has just
/// sent something may be about to write the next.
const PAUSE: Duration = Duration::from_secs(1);
const MAYBE_CHANGED: &str =
    "It is not known whether your change was sent. Look before you send it again";

/// A change of the message `item`, as it was written.
#[derive(PartialEq)]
struct Change {
    scope: Scope,
    item: ItemRef,
    text: String,
    /// Whom the text mentions, and where.
    marks: Vec<MentionMark>,
    /// Whether the message mentioned somebody before.
    had_mentions: bool,
}

#[derive(Default, PartialEq)]
pub(crate) struct EditsOut {
    /// With the worker, by their numbers.
    out: BTreeMap<u64, Change>,
    /// Not sent, the oldest first.
    kept: Vec<Change>,
    /// Since when one is back in the message box, until the user has had a look at it.
    unseen: Option<Instant>,
    /// How many went with a session that ended by itself, until the user is told.
    lost: usize,
}

/// By hand: what somebody wrote, and in which room, is theirs.
impl std::fmt::Debug for EditsOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditsOut")
            .field("out", &self.out.len())
            .field("kept", &self.kept.len())
            .field("lost", &self.lost)
            .finish_non_exhaustive()
    }
}

impl EditsOut {
    /// The session ends: there is no message left that they could change. They are counted, unless
    /// the user logged out (`by_user`).
    pub(super) fn end(&mut self, by_user: bool) {
        let lost = self.lost + self.out.len() + self.kept.len();
        *self = Self::default();
        if !by_user {
            self.lost = lost;
        }
    }

    /// Whether one is with the worker, which has not said yet what became of it.
    pub(super) fn any_out(&self) -> bool {
        !self.out.is_empty()
    }

    /// Whether anything is here that would be lost with the page.
    pub(super) fn any(&self) -> bool {
        !self.out.is_empty() || !self.kept.is_empty()
    }

    /// Keeps `change`, unless the same message was changed once more after it.
    fn keep(&mut self, change: Change) {
        let newer = self.out.values().any(|out| out.item == change.item);
        self.kept.retain(|kept| kept.item != change.item);
        if newer {
            return;
        }
        if self.kept.len() == MOST_KEPT {
            self.kept.remove(0);
        }
        self.kept.push(change);
    }

    /// Our message `item` was deleted here, or is not to be sent: nothing is left to change.
    pub(super) fn forget(&mut self, item: &ItemRef) {
        self.kept.retain(|kept| kept.item != *item);
        self.out.retain(|_, out| out.item != *item);
    }

    /// For the tests: since when one is back in the message box.
    #[cfg(test)]
    pub(super) fn back_since(&mut self) -> Option<&mut Instant> {
        self.unseen.as_mut()
    }

    /// The room is gone from the list.
    pub(super) fn forget_room(&mut self, room_id: &str) {
        self.kept.retain(|kept| kept.scope.0 != room_id);
        self.out.retain(|_, out| out.scope.0 != room_id);
    }
}

impl App {
    /// The change in the message box goes to the worker, as number `send`.
    pub(super) fn hand_edit(&mut self, send: u64, item: ItemRef) {
        let Some(scope) = self.attach_scope() else {
            return;
        };
        let (marks, had_mentions) = self.marks_of_edit();
        let change = Change {
            scope,
            item,
            text: self.composer.text().to_owned(),
            marks,
            had_mentions,
        };
        // What was kept of the same message is older.
        self.edits.kept.retain(|kept| kept.item != change.item);
        self.edits.out.insert(send, change);
    }

    pub(super) fn on_edit_queued(&mut self, send: u64) {
        self.edits.out.remove(&send);
    }

    pub(super) fn on_edit_not_sent(&mut self, send: u64, reason: &str) {
        // While the worker crashes, the crash's rescue keeps it with the others.
        if !self.worker_crashing {
            self.keep_edit(send, reason);
        }
    }

    pub(super) fn on_edit_unsure(&mut self, send: u64) {
        if self.worker_crashing {
            self.crash_unsure = true;
        } else {
            self.keep_edit(send, MAYBE_CHANGED);
        }
    }

    fn keep_edit(&mut self, send: u64, said: &str) {
        let Some(change) = self.edits.out.remove(&send) else {
            return;
        };
        // A room that was left meanwhile has no conversation for it to come back to.
        if !self.rooms.iter().any(|room| room.id == change.scope.0) {
            return self.show_toast(said.to_owned());
        }
        let here = self.attach_scope().as_ref() == Some(&change.scope);
        let shown = |message: &Message| message.item.as_ref() == Some(&change.item);
        let place = if !here {
            "it waits in its conversation"
        } else if self.messages().iter().any(shown) {
            "it comes back into the message box"
        } else {
            "it comes back once its message is shown"
        };
        self.edits.keep(change);
        self.show_toast(format!("{said}: {place}"));
    }

    /// The worker that had them is gone, and answers nothing any more. True if there were any.
    pub(super) fn keep_edits_on_restart(&mut self) -> bool {
        let out = std::mem::take(&mut self.edits.out);
        let any = !out.is_empty();
        for change in out.into_values() {
            self.edits.keep(change);
        }
        any
    }

    /// A message of ours is with the server, which calls it `event_id`: changes of it follow.
    pub(super) fn on_message_went(&mut self, number: &str, event_id: &str) {
        let edits = &mut self.edits;
        for change in edits.out.values_mut().chain(&mut edits.kept) {
            if matches!(&change.item, ItemRef::Transaction(waits) if waits == number) {
                change.item = ItemRef::Event(event_id.to_owned());
            }
        }
    }

    /// Whether the message box can take a change now: it is empty, nothing else is meant to go with
    /// what is written next, and nobody types.
    fn free_for_an_edit(&self) -> bool {
        let typed = self.verify.last_key;
        let quiet = typed.is_none_or(|last| last.elapsed() >= PAUSE);
        self.composer.is_empty()
            && self.compose_mode == ComposeMode::Normal
            && self.edit_stash.is_none()
            && self.attachments().is_empty()
            && self.recording_here().is_none()
            && !self.logged_out
            && quiet
    }

    /// Puts the newest change that waits in the open conversation back into the message box, once
    /// that is free and the message is shown.
    pub(super) fn edits_tick(&mut self) {
        match std::mem::take(&mut self.edits.lost) {
            0 => {}
            1 => self.tell_until_read("A change of a message was not sent when the session ended"),
            n => self.tell_until_read(&format!(
                "{n} changes of messages were not sent when the session ended"
            )),
        }
        if self.edits.kept.is_empty() || !self.free_for_an_edit() {
            return;
        }
        let Some((at, index)) = self.edit_shown_here() else {
            return;
        };
        let change = self.edits.kept.remove(at);
        let Some(message) = self.messages().get(index) else {
            return;
        };
        if !message.editable() {
            if message.kind == MsgKind::Redacted {
                self.show_toast("The message was deleted, and your change of it was not sent");
            }
            return;
        }
        self.edit_in_composer(index, &change.text, (change.marks, change.had_mentions));
        self.edits.unseen = Some(Instant::now());
        self.dirty = true;
    }

    /// The newest that waits in the open conversation and whose message is shown there: where it
    /// is kept, and the message.
    fn edit_shown_here(&self) -> Option<(usize, usize)> {
        let here = self.attach_scope()?;
        let mut kept = self.edits.kept.iter().enumerate().rev();
        kept.find_map(|(at, change)| {
            if change.scope != here {
                return None;
            }
            let mut shown = self.messages().iter();
            let index = shown.position(|message| message.item.as_ref() == Some(&change.item))?;
            Some((at, index))
        })
    }

    /// Before an input is dealt with: whether the user has seen by now the change that came back
    /// into the message box by itself.
    pub(super) fn look_at_edit_back(&mut self, input: Input) {
        let here = matches!(self.compose_mode, ComposeMode::Edit(_));
        let since = self.edits.unseen;
        if since.is_some_and(|since| !here || self.has_looked(since, input)) {
            self.edits.unseen = None;
        }
    }

    /// Enter for a change that the user has not seen yet: it is asked for once more.
    pub(super) fn edit_back_refuses_send(&mut self) -> bool {
        let unseen = self.edits.unseen.is_some();
        if unseen {
            self.ask_to_send_again("your change");
        }
        unseen
    }
}

#[cfg(test)]
mod tests;
