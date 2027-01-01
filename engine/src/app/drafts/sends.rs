//! The text of a message that was sent is still a draft until the send queue holds the message: the
//! store keeps it, and it comes back into its conversation if the message never gets there. The same
//! goes for the caption of files, and for a message that the user discards after it failed.

use super::Drafts;
use crate::app::attach::Scope;
use crate::app::{App, ComposeMode};
use crate::model::ItemRef;

/// A send handed to the worker whose text was the draft of its conversation: a new
/// message (its number is the [`crate::matrix::MatrixCmd::Send`]'s), the caption of
/// files (that of the [`crate::matrix::MatrixCmd::SendFiles`]) or that of a big file the
/// browser uploads around the send queue (the upload's number, `app::big_upload`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::app) enum Hand {
    Text(u64),
    Files(u64),
    Big(u64),
}

/// What such a send took from the composer, to give it back if it never reaches the
/// send queue.
pub(super) struct Handed {
    pub(super) scope: Scope,
    pub(super) text: String,
    /// When it was handed, among the others: their texts are stored in that order.
    order: u64,
}

/// Hand-written: what was written stays out of logs.
impl std::fmt::Debug for Handed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handed({} bytes)", self.text.len())
    }
}

/// Where a text given back went (`App::put_text_back`).
enum Back {
    /// Nowhere, nor is anything said: the account logged out.
    Dropped,
    /// Its room was left.
    Nowhere,
    /// Into the open conversation.
    Composer,
    /// Into the draft of a conversation not open.
    Waiting,
}

impl Drafts {
    /// The number for the next new message.
    pub(in crate::app) fn next_send(&mut self) -> u64 {
        self.sends += 1;
        self.sends
    }

    /// The number of the message handed to the worker last.
    #[cfg(test)]
    pub(in crate::app) fn last_send(&self) -> u64 {
        self.sends
    }

    /// A message, or files with a caption, handed to the worker and not answered yet:
    /// leaving now could lose the text, or bring it back at the next start although it
    /// was sent. (The caption of a big upload waits for the upload, which a page closed
    /// ends anyway.)
    pub(crate) fn texts_out(&self) -> bool {
        self.handed
            .keys()
            .any(|hand| matches!(hand, Hand::Text(_) | Hand::Files(_)))
    }

    /// Whether one of room `room_id` is, the caption of a big upload with them.
    pub(in crate::app) fn texts_out_in(&self, room_id: &str) -> bool {
        self.handed.values().any(|handed| handed.scope.0 == room_id)
    }

    /// All of them, each with its conversation.
    pub(in crate::app) fn on_their_way(&self) -> impl Iterator<Item = (Hand, &Scope)> {
        self.handed
            .iter()
            .map(|(hand, handed)| (*hand, &handed.scope))
    }

    /// Whether what `hand` stands for is with the worker.
    pub(in crate::app) fn is_out(&self, hand: Hand) -> bool {
        self.handed.contains_key(&hand)
    }

    /// Takes the messages and files' captions out: the text of each conversation's, in
    /// the order it was written. The captions of big uploads stay.
    pub(super) fn take_sends_out(&mut self) -> Vec<(Scope, String)> {
        let mut out: Vec<(Hand, u64)> = self
            .handed
            .iter()
            .filter(|(hand, _)| matches!(hand, Hand::Text(_) | Hand::Files(_)))
            .map(|(hand, handed)| (*hand, handed.order))
            .collect();
        out.sort_unstable_by_key(|(_, order)| *order);
        let mut texts: Vec<(Scope, String)> = Vec::new();
        for (hand, _) in out {
            let Some(Handed { scope, text, .. }) = self.handed.remove(&hand) else {
                continue;
            };
            match texts.iter_mut().find(|(kept, _)| *kept == scope) {
                Some((_, kept)) => {
                    kept.push_str("\n\n");
                    kept.push_str(&text);
                }
                None => texts.push((scope, text)),
            }
        }
        texts
    }

    /// The text of the sends from `scope` that are out, which the store is to keep
    /// until the send queue holds them, in the order it was written (whatever sent it).
    /// `None` if none is out.
    pub(super) fn held_text(&self, scope: &Scope) -> Option<String> {
        let mut held: Vec<&Handed> = self
            .handed
            .values()
            .filter(|handed| handed.scope == *scope)
            .collect();
        held.sort_by_key(|handed| handed.order);
        let texts: Vec<&str> = held
            .into_iter()
            .map(|handed| handed.text.as_str())
            .collect();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }

    /// What the store is to hold for `scope`, whose unsent text is `text`: while sends
    /// from there are out, their text first (it was written first), then `text`. Every
    /// write of a draft stores this, so that none leaves out what another kept: the
    /// caption of a big upload stays stored while the user writes on, and a message sent
    /// meanwhile stays only until the send queue holds it.
    pub(super) fn to_store(&self, scope: &Scope, text: String) -> String {
        match self.held_text(scope) {
            Some(held) if text.is_empty() => held,
            Some(held) => format!("{held}\n\n{text}"),
            None => text,
        }
    }

    /// The message `item` is discarded: whether for the first time (its text is put
    /// back then, and only then). The last few are remembered: the timeline shows one
    /// gone well before that many more are discarded.
    pub(in crate::app) fn discard_once(&mut self, item: &ItemRef) -> bool {
        const REMEMBERED: usize = 64;
        if self.discarded.contains(item) {
            return false;
        }
        if self.discarded.len() >= REMEMBERED {
            self.discarded.pop_front();
        }
        self.discarded.push_back(item.clone());
        true
    }
}

impl App {
    /// `text`, the draft of `scope`, was handed to the worker in the send `hand`.
    pub(in crate::app) fn hand_draft(&mut self, hand: Hand, scope: Scope, text: String) {
        if text.trim().is_empty() {
            return;
        }
        self.drafts.hands += 1;
        let order = self.drafts.hands;
        self.drafts
            .handed
            .insert(hand, Handed { scope, text, order });
    }

    /// The send queue holds what `hand` sent: its text is no draft any more. The store
    /// keeps what else is out from there, and what is written there now
    /// (`Drafts::to_store`). Stale answers are ignored.
    pub(in crate::app) fn draft_queued(&mut self, hand: Hand) {
        let Some(handed) = self.drafts.handed.remove(&hand) else {
            return;
        };
        if self.logged_out {
            return;
        }
        let scope = handed.scope;
        self.queued.went_over(&scope.0);
        if self.draft_scope().as_ref() == Some(&scope) {
            self.write_draft(true);
        } else if let Some(text) = self.waiting_draft(&scope) {
            let kept = self.drafts.to_store(&scope, text.clone());
            if self.drafts.stored.get(&scope) != Some(&kept) {
                self.write_draft_of(scope, text);
            }
        }
    }

    /// What `hand` took is gone with its room: nothing to give back, nor to keep.
    pub(in crate::app) fn forget_hand(&mut self, hand: Hand) {
        self.drafts.handed.remove(&hand);
    }

    /// What `hand` sent never reached the send queue: its text goes back to its
    /// conversation, above anything written there since, and into the store. A toast
    /// says why (`reason`). Stale answers are ignored.
    /// False if `hand` took no text (files without a caption) or was answered already.
    pub(in crate::app) fn draft_not_sent(&mut self, hand: Hand, reason: &str) -> bool {
        self.give_draft_back(hand, &format!("{reason}. Nothing was sent"))
    }

    /// Puts the text `hand` took back, saying `said` and where it went. False if `hand`
    /// took no text or was answered already.
    pub(in crate::app) fn give_draft_back(&mut self, hand: Hand, said: &str) -> bool {
        let Some(Handed { scope, text, .. }) = self.drafts.handed.remove(&hand) else {
            return false;
        };
        match self.put_text_back(scope, &text) {
            Back::Dropped => {}
            Back::Nowhere => self.show_toast(said),
            Back::Composer => self.show_toast(format!("{said}: the text is back in the composer")),
            Back::Waiting => self.show_toast(format!("{said}: the text waits in its conversation")),
        }
        true
    }

    /// The worker that had the messages and the files' captions out is gone (a crash, a
    /// restart of the session): none of them will be answered, and their texts come
    /// back, each to its conversation, as `give_draft_back` puts them, without a toast
    /// for each (the caller says it once). The newest goes back first, so that the oldest
    /// ends up on top, as they were written. The caption of a big upload stays: the
    /// upload waits to be tried again. True if any text came back.
    pub(in crate::app) fn give_sends_back_on_restart(&mut self) -> bool {
        let mut out: Vec<(u64, Hand)> = self
            .drafts
            .handed
            .iter()
            .filter(|(hand, _)| matches!(hand, Hand::Text(_) | Hand::Files(_)))
            .map(|(hand, handed)| (handed.order, *hand))
            .collect();
        out.sort_unstable_by_key(|(order, _)| std::cmp::Reverse(*order));
        // All are taken first: one given back is then stored without the others above it
        // (`Drafts::to_store`), which come back into the text themselves.
        let out: Vec<Handed> = out
            .into_iter()
            .filter_map(|(_, hand)| self.drafts.handed.remove(&hand))
            .collect();
        let mut back = false;
        for Handed { scope, text, .. } in out {
            back |= matches!(
                self.put_text_back(scope, &text),
                Back::Composer | Back::Waiting
            );
        }
        back
    }

    /// Puts `text`, which a send took from `scope`, back there: into the composer if it
    /// is open (`put_back_open`), or into the draft waiting there, and into the store.
    fn put_text_back(&mut self, scope: Scope, text: &str) -> Back {
        if self.logged_out {
            return Back::Dropped;
        }
        // A room that was left meanwhile has no conversation for it to go back to.
        if !self.has_drafts_of(&scope.0) {
            return Back::Nowhere;
        }
        if self.draft_scope().as_ref() == Some(&scope) {
            self.put_unseen_above(&scope, text, Vec::new(), false);
            self.note_draft();
            self.save_draft();
            Back::Composer
        } else {
            let merged = self.put_unseen_elsewhere(&scope, text, false);
            self.write_draft_of(scope, merged);
            Back::Waiting
        }
    }

    /// A message of ours that was not sent is discarded: its text comes back into the
    /// open conversation's draft, above anything written since, so that one click loses
    /// nothing.
    pub(in crate::app) fn put_discarded_back(&mut self, text: &str) {
        let Some(scope) = self.draft_scope() else {
            return;
        };
        self.put_unseen_above(&scope, text, Vec::new(), false);
        self.note_draft();
        self.save_draft();
        self.show_toast("Discarded: the text is back in the composer");
    }

    /// Puts `text` (with its `marks`) back where the open conversation's draft is: the
    /// composer, or behind an edit or a command begun meanwhile. Above what is there: it was
    /// written first.
    pub(super) fn put_back_open(
        &mut self,
        scope: &Scope,
        text: &str,
        mut marks: Vec<crate::complete::MentionMark>,
    ) {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            // Where the draft the edit put aside waits, as that draft's own text would
            // go: behind a command kept there it is not put above the command.
            self.merge_into_edit_stash(scope, text);
        } else if self.takes_caption(scope, self.composer.text()) {
            self.attach
                .merge_stashed_draft(scope.clone(), text.to_owned());
        } else if self.waits_for(scope, self.composer.text()) {
            // A command is being written: the text waits aside.
            self.put_aside_above(scope, text, marks);
        } else if self.composer.text().trim().is_empty() && !self.drafts.aside.contains_key(scope) {
            // Also into a reply that was begun but not written yet, as when a reply is
            // begun over a draft.
            self.composer.set_text(text);
            self.clear_completion_marks();
            crate::complete::anchor_marks_in_segment(text, &mut marks, 0);
            self.complete.marks = marks;
            self.sync_completion();
        } else {
            // (A command was deleted: what was aside for it is below as well.)
            self.restore_aside_draft();
            self.merge_draft_with_marks(text, marks);
        }
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
    }
}

#[cfg(test)]
mod tests;
