//! Changes of our messages, from Enter until the worker has put them into the send queue. One that
//! was not sent comes back as what it was: a change of that message, never a new one. It goes into
//! the message box once its conversation is open, the message is shown and the box is free. Until
//! then it is kept here, for as long as the session lasts.
//!
//! A change of a message that was just being sent is in the store, too, but the SDK may still drop it
//! (see `matrix::rooms::noted`). Its text stays here until it is known what became of it. If the worker
//! or its session ends before that, the next one is asked.
//!
//! The changes of a message that the user deletes are put aside ([`aside`]).

mod aside;

use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

use super::attach::Scope;
use super::typed::Input;
use super::unsure::LAST_MESSAGE;
use super::{App, ComposeMode};
use crate::complete::MentionMark;
use crate::matrix::{MatrixCmd, NotedEdit};
use crate::model::{ItemRef, Message, MsgKind};
use crate::time::Instant;

/// How many are here at most. One more stays in the message box.
const MOST: usize = 20;
/// Of how many messages that went out it is known here what the server calls them.
const WENT: usize = 50;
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
    /// What the worker calls it, once it is noted beside the send queue.
    noted: Option<NotedEdit>,
}

impl Change {
    /// Whether it has this `number` beside the send queue, and in it.
    fn is_noted_as(&self, number: &str) -> bool {
        let noted = self.noted.as_ref();
        noted.is_some_and(|noted| noted.change == number)
    }
}

/// Each has the number it was sent with. The app counts them, and never begins anew, so that of two
/// changes the later one has the higher number, also after the worker was started again.
#[derive(Default, PartialEq)]
pub(crate) struct EditsOut {
    /// With the worker.
    out: BTreeMap<u64, Change>,
    /// In the store, which would lose none with the session, but the SDK may still drop them.
    noted: BTreeMap<u64, Change>,
    /// Not sent: of each message one at most.
    kept: BTreeMap<u64, Change>,
    /// Of messages that the user deleted. They count for nothing.
    aside: aside::AllAside,
    /// Messages that went out: the number in the send queue, and the id from the server. The
    /// timeline shows one under that number for a moment longer.
    went: VecDeque<(String, String)>,
    /// Since when one is back in the message box, until the user has had a look at it.
    unseen: Option<Instant>,
}

/// By hand: what somebody wrote, and in which room, is theirs.
impl std::fmt::Debug for EditsOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditsOut")
            .field("out", &self.out.len())
            .field("noted", &self.noted.len())
            .field("kept", &self.kept.len())
            .finish_non_exhaustive()
    }
}

impl EditsOut {
    /// How many there are beside the store. With the session they go: there is no message left then
    /// that they could change.
    pub(super) fn count(&self) -> usize {
        self.out.len() + self.kept.len()
    }

    /// Whether one is with the worker, which has not said yet what became of it.
    pub(super) fn any_out(&self) -> bool {
        !self.out.is_empty()
    }

    /// Whether anything is here that would be lost with the page.
    pub(super) fn any(&self) -> bool {
        !self.out.is_empty() || !self.kept.is_empty()
    }

    /// Whether there is no room for a change of `item`. (What is kept of it already makes room.)
    fn full_for(&self, item: &ItemRef) -> bool {
        let item = self.by_its_id(item.clone());
        let here = self.noted.values().chain(self.kept.values());
        let here = here.filter(|here| here.item != item);
        self.out.len() + here.count() >= MOST
    }

    /// Keeps `change`, which was sent as number `send`, and says whether it did: a later change of
    /// the same message counts instead, wherever that is.
    fn keep(&mut self, send: u64, change: Change) -> bool {
        if self.is_later_here(send, &change.item) {
            return false;
        }
        self.kept.retain(|_, kept| kept.item != change.item);
        self.kept.insert(send, change);
        true
    }

    /// Whether a change of `item` is here that was made after number `send`.
    fn is_later_here(&self, send: u64, item: &ItemRef) -> bool {
        let later = |(_, other): (&u64, &Change)| other.item == *item;
        let all = [&self.out, &self.noted, &self.kept];
        all.iter().any(|all| all.range(send..).any(later))
    }

    /// Number `send` is in the send queue. An earlier change of the same message must not undo it.
    fn queued(&mut self, send: u64) {
        self.in_store(send);
        self.noted.remove(&send);
        self.aside.queued(send);
    }

    /// The store has number `send` no more: only this and the worker know of it. False if it is not known
    /// here.
    fn out_again(&mut self, send: u64) -> bool {
        self.aside.not_sent(send);
        if let Some(change) = self.noted.remove(&send) {
            self.out.insert(send, change);
        }
        self.out.contains_key(&send)
    }

    /// Number `send` is in the store: no earlier change of the same message counts any more.
    fn in_store(&mut self, send: u64) {
        if let Some(change) = self.out.remove(&send) {
            let stays = |n: &u64, other: &mut Change| *n > send || other.item != change.item;
            self.out.retain(stays);
            self.noted.retain(stays);
            self.kept.retain(stays);
            self.noted.insert(send, change);
        }
    }

    /// The message that was `number` in the send queue is with the server, which calls it
    /// `event_id`: changes of it follow.
    fn follow(&mut self, number: String, event_id: String) {
        // Or it was a change itself, and is done.
        self.noted.retain(|_, change| !change.is_noted_as(&number));
        let waited = ItemRef::Transaction(number.clone());
        let sent = ItemRef::Event(event_id);
        self.aside.follow(&number, &waited, &sent);
        let out = self.out.values_mut().chain(self.noted.values_mut());
        for change in out.filter(|out| out.item == waited) {
            change.item = sent.clone();
        }
        let of_it = |_: &u64, kept: &mut Change| kept.item == waited;
        let kept: Vec<_> = self.kept.extract_if(.., of_it).collect();
        for (send, mut change) in kept {
            change.item = sent.clone();
            // (Unless a later one is here, which has the id already.)
            self.keep(send, change);
        }
    }

    /// `item`, by what the server calls it if that is known.
    pub(super) fn by_its_id(&self, item: ItemRef) -> ItemRef {
        let ItemRef::Transaction(number) = &item else {
            return item;
        };
        let went = self.went.iter().find(|(theirs, _)| theirs == number);
        went.map_or(item, |(_, id)| ItemRef::Event(id.clone()))
    }

    /// Whether one of the room `room_id` is here that would be lost with the page.
    pub(super) fn in_room(&self, room_id: &str) -> bool {
        let mut all = self.out.values().chain(self.kept.values());
        all.any(|change| change.scope.0 == room_id)
    }

    /// Whether one of the room `room_id` waits to come back, or may still have to.
    pub(super) fn needs_room(&self, room_id: &str) -> bool {
        let mut noted = self.noted.values();
        self.in_room(room_id) || noted.any(|change| change.scope.0 == room_id)
    }

    /// The user throws away a change of our message `item` that was refused. So that one got into the
    /// send queue, and nobody waits for it any more. (Another one that is on its way, or was not sent,
    /// is not in the queue, and stays.) The same if the message is thought to be deleted: that one must
    /// not come back with it.
    pub(super) fn thrown_away(&mut self, item: &ItemRef) {
        let item = self.by_its_id(item.clone());
        self.aside.thrown_away(&item);
        self.noted.retain(|_, noted| noted.item != item);
    }

    /// Whether what had this number in the send queue is with the server, as far as was told lately.
    fn has_gone(&self, number: &str) -> bool {
        self.went.iter().any(|(theirs, _)| theirs == number)
    }

    /// For the tests: since when one is back in the message box.
    #[cfg(test)]
    pub(super) fn back_since(&mut self) -> Option<&mut Instant> {
        self.unseen.as_mut()
    }

    /// The room is gone from the list.
    pub(super) fn forget_room(&mut self, room_id: &str) {
        self.kept.retain(|_, kept| kept.scope.0 != room_id);
        self.noted.retain(|_, noted| noted.scope.0 != room_id);
        self.out.retain(|_, out| out.scope.0 != room_id);
        self.aside.forget_room(room_id);
    }
}

impl App {
    /// Whether the change of `item` in the message box has to stay there, as too many wait
    /// already. The user is told.
    pub(super) fn too_many_edits(&mut self, item: &ItemRef) -> bool {
        let full = self.edits.full_for(item);
        if full {
            self.show_toast(format!(
                "{MOST} changes of messages wait already; this one stays in the message box"
            ));
        }
        full
    }

    /// The change in the message box goes to the worker, as number `send`.
    pub(super) fn hand_edit(&mut self, send: u64, item: ItemRef) {
        let Some(scope) = self.attach_scope() else {
            return;
        };
        let (marks, had_mentions) = self.marks_of_edit();
        let change = Change {
            scope,
            item: self.edits.by_its_id(item),
            text: self.composer.text().to_owned(),
            marks,
            had_mentions,
            noted: None,
        };
        // What was kept of the same message is older.
        self.edits.kept.retain(|_, kept| kept.item != change.item);
        self.edits.out.insert(send, change);
    }

    pub(super) fn on_edit_queued(&mut self, send: u64) {
        if let Some(change) = self.edits.out.get(&send) {
            self.queued.went_over(&change.scope.0);
        }
        self.edits.queued(send);
    }

    pub(super) fn on_edit_noted(&mut self, edit: NotedEdit) {
        if let Some(change) = self.edits.out.get(&edit.send) {
            self.queued.went_over(&change.scope.0);
        }
        // Its message was just being sent. Both may be out by the time that this is told.
        if self.edits.has_gone(&edit.change) {
            return self.edits.queued(edit.send);
        }
        self.edits.in_store(edit.send);
        self.edits.aside.is_noted(&edit);
        if let Some(change) = self.edits.noted.get_mut(&edit.send) {
            change.noted = Some(edit);
        }
    }

    pub(super) fn on_edit_not_sent(&mut self, send: u64, reason: &str) {
        // While the worker crashes, the crash's rescue keeps it with the others.
        if self.worker_crashing {
            self.edits.out_again(send);
        } else {
            self.keep_edit(send, reason);
        }
    }

    pub(super) fn on_edit_unsure(&mut self, send: u64) {
        if self.worker_crashing {
            let known = self.edits.out_again(send);
            self.unsure_after_crash(known, LAST_MESSAGE);
        } else {
            self.keep_edit(send, MAYBE_CHANGED);
        }
    }

    /// Number `send` was not sent, or may not have been, as `said` says: it comes back. Nothing is
    /// said of one that the user has replaced by a later one since: that one counts.
    fn keep_edit(&mut self, send: u64, said: &str) {
        let edits = &mut self.edits;
        edits.aside.not_sent(send);
        let change = edits.out.remove(&send);
        let Some(change) = change.or_else(|| edits.noted.remove(&send)) else {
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
        if self.edits.keep(send, change) {
            self.show_toast(format!("{said}: {place}"));
        }
    }

    /// The worker that had them is gone, and answers nothing any more. True if there were any.
    /// (What is noted is in the store: see [`Self::watch_edits_again`].)
    pub(super) fn keep_edits_on_restart(&mut self) -> bool {
        let out = std::mem::take(&mut self.edits.out);
        let any = !out.is_empty();
        self.edits.aside.none_is_out();
        // The later one of two first.
        for (send, change) in out.into_iter().rev() {
            self.edits.keep(send, change);
        }
        any
    }

    /// A session begins after another. What became of the changes that were noted in that one it has to
    /// look up: nobody may have said it.
    pub(super) fn watch_edits_again(&mut self) {
        let noted = self.edits.noted.values();
        self.watch_edits(noted.filter_map(|change| change.noted.clone()).collect());
    }

    fn watch_edits(&mut self, noted: Vec<NotedEdit>) {
        if !noted.is_empty() {
            self.send_matrix(MatrixCmd::WatchEdits(noted));
        }
    }

    /// The message `item` was to be deleted, and is still there. Its changes are back. (Only those are
    /// asked for: the others are watched as they were.)
    pub(super) fn on_not_deleted(&mut self, item: &ItemRef) {
        let noted = self.edits.is_not_deleted(item);
        self.watch_edits(noted);
        self.list_again_what_needs_it();
    }

    /// A message of ours has just gone out. The timeline is a moment behind.
    pub(super) fn on_message_went(&mut self, number: String, event_id: String) {
        self.files_went(&[(number.clone(), event_id.clone())]);
        let edits = &mut self.edits;
        if edits.went.len() == WENT {
            edits.went.pop_front();
        }
        edits.went.push_back((number.clone(), event_id.clone()));
        edits.follow(number, event_id);
    }

    /// The timeline shows these messages of ours by their ids. They may be old ones, and many: they
    /// take no place among those that have just gone out.
    pub(super) fn on_messages_found(&mut self, found: Vec<(String, String)>) {
        self.files_went(&found);
        for (number, event_id) in found {
            self.edits.follow(number, event_id);
        }
    }

    /// Whether the message box can take a change now: the user sees it, it is empty, nothing else is
    /// meant to go with what is written next, and nobody types.
    fn free_for_an_edit(&self) -> bool {
        let typed = self.verify.last_key;
        let quiet = typed.is_none_or(|last| last.elapsed() >= PAUSE);
        self.chat_in_sight()
            && self.composer.is_empty()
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
        if self.edits.kept.is_empty() || !self.free_for_an_edit() {
            return;
        }
        let Some((send, index)) = self.edit_shown_here() else {
            return;
        };
        let change = self.edits.kept.remove(&send);
        let (Some(change), Some(message)) = (change, self.messages().get(index)) else {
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

    /// The newest that waits in the open conversation and whose message is shown there: its number,
    /// and the message.
    fn edit_shown_here(&self) -> Option<(u64, usize)> {
        let here = self.attach_scope()?;
        let mut kept = self.edits.kept.iter().rev();
        kept.find_map(|(send, change)| {
            if change.scope != here {
                return None;
            }
            // (One is shown as deleted for a moment longer if the user keeps it after all.)
            let is_it = |message: &Message| {
                message.item.as_ref() == Some(&change.item)
                    && message.delete_error.is_none()
                    && !message.waits.deletion
            };
            Some((*send, self.messages().iter().position(is_it)?))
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
