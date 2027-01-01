//! The draft on its way into the store, which the worker writes: after a pause in typing, when the
//! conversation is left, and as the app closes. If the store refuses one it is tried again, less and
//! less often. Those of a room that is gone are forgotten, here and there.
//!
//! While there is no worker to take it, `offline.rs` keeps it.

use std::time::Duration;

use super::aside::is_slash_command;
use super::offline::OfflineDraft;
use crate::app::attach::Scope;
use crate::app::{App, ComposeMode};
use crate::matrix::MatrixCmd;
use crate::time::Instant;

/// How long nothing must be typed before the draft is saved, so that a crash, a kill
/// or a closed tab loses little: at most what was typed in the last second. (A write
/// to the store costs little next to that; it was 3 s.)
pub(in crate::app) const IDLE: Duration = Duration::from_secs(1);

/// How often the user is told at most that a draft could not be stored (it is tried
/// again after each pause meanwhile).
const TELL_UNSAVED_AGAIN: Duration = Duration::from_secs(60);

/// A draft the store refused is written again after this many idle pauses (5 s, 15 s,
/// then every minute), counted from its last refusal: a store that keeps failing (a
/// full disk, a used-up quota) is not asked every second. A change to the draft starts
/// again from the first.
const RETRY_PAUSES: [u32; 3] = [5, 15, 60];

impl App {
    /// Looks at the draft again, to know whether and when it changed. Called after
    /// everything the user does, and before the draft is judged.
    pub(in crate::app) fn note_draft(&mut self) {
        self.reclaim_aside_if_plain();
        self.note_draft_as_it_is();
    }

    /// `note_draft`, without putting a draft kept aside for a command back into the
    /// composer first.
    fn note_draft_as_it_is(&mut self) {
        self.note_unseen_draft();
        let Some(scope) = self.draft_scope() else {
            self.drafts.seen = None;
            return;
        };
        let text = self.draft_text(&scope);
        match &mut self.drafts.seen {
            Some((seen, last)) if *seen == scope => {
                if *last != text {
                    *last = text;
                    self.drafts.touched = true;
                    self.drafts.changed = Some(Instant::now());
                    // A new draft: the store gets its first try soon again.
                    self.drafts.refusals.remove(&scope);
                }
            }
            // Another conversation: what is in the composer now was not typed just now.
            _ => {
                self.drafts.seen = Some((scope, text));
                self.drafts.touched = false;
                self.drafts.changed = None;
            }
        }
    }

    /// Hands the open conversation's draft to the worker if the store holds something
    /// else. Called before the conversation is left and before quitting.
    pub(in crate::app) fn save_draft(&mut self) {
        self.write_draft(false);
    }

    /// Before files go with a caption: the conversation's draft is stored as it is, if
    /// it is not yet. Unlike `save_draft`, a draft kept aside for a command is not put
    /// back into the composer first (it is stored beside the caption all the same): the
    /// caption goes alone, and the draft kept aside comes back once it went, as after a
    /// message (`send_attachments`).
    pub(in crate::app) fn save_draft_before_files(&mut self) {
        self.note_draft_as_it_is();
        self.write_noted_draft(false);
    }

    /// Saves the active room or thread draft to the worker immediately if connected and
    /// different from what is known to be stored (called when the browser tab is hidden
    /// or unloading, without waiting for the idle pause).
    pub fn flush_draft(&mut self) {
        if !self.logged_out {
            self.save_draft();
        }
    }

    /// Whether the store has said that it holds all that is written and not sent: the open
    /// conversation's draft as it is now, and none that it refused or has not answered yet, or
    /// that is kept here until there is a worker again, whatever conversation or account it is of.
    /// Never while the composer has something that is no draft (`draft_text` leaves it out): an
    /// edit, an `/upload`, or a command above a saved draft that is kept aside. The browser
    /// asks before it loads the page again by itself.
    pub fn drafts_stored(&self) -> bool {
        if !self.drafts.unsaved.is_empty()
            || self.offline_drafts.total_dirty() > 0
            || self.offline_drafts.waits_for_an_answer()
        {
            return false;
        }
        let written = self.composer.text();
        if matches!(self.compose_mode, ComposeMode::Edit(_))
            || crate::upload::command_argument(written).is_some()
        {
            return false;
        }
        let Some(scope) = self.draft_scope() else {
            return written.trim().is_empty();
        };
        if self.drafts.aside.contains_key(&scope) && is_slash_command(written) {
            return false;
        }
        let text = self.drafts.to_store(&scope, self.draft_text(&scope));
        match self.drafts.stored.get(&scope) {
            Some(stored) => *stored == text,
            None => text.is_empty() && !self.is_kept_otherwise(&scope, &text, false),
        }
    }

    /// After a message was sent: its text is no draft any more. Unlike `save_draft`
    /// this also clears the store where it is not known what that holds of the
    /// conversation's drafts.
    pub(in crate::app) fn forget_sent_draft(&mut self) {
        self.write_draft(true);
    }

    /// `unknown_differs`: what to assume where it is not known what the store holds (the
    /// worker went, or it refused the last draft). Normally that it is nothing, so an empty
    /// composer the user did not touch needs no command. An emptied one does.
    pub(super) fn write_draft(&mut self, unknown_differs: bool) {
        self.note_draft();
        self.write_noted_draft(unknown_differs);
    }

    /// `write_draft`, once the draft was looked at (`note_draft`).
    fn write_noted_draft(&mut self, unknown_differs: bool) {
        let Some(scope) = self.draft_scope() else {
            return;
        };
        let text = self.draft_text(&scope);
        self.drafts.changed = None;
        // What was sent from here stays stored above it until the send queue holds it
        // (`draft_queued`), so that a failure, a crash or a kill meanwhile never loses
        // it, nor what is written meanwhile.
        let text = self.drafts.to_store(&scope, text);
        if !self.is_kept_otherwise(&scope, &text, unknown_differs) {
            return;
        }
        if !self.is_demo() && !self.worker_live() {
            // Track every room/thread draft modified while the worker is down so
            // reconnect flushes all of them and quitting writes them to disk. One the
            // store refused stays marked so.
            self.record_offline(scope, text);
            self.drafts.touched = true;
            return;
        }
        self.drafts.unsaved.remove(&scope);
        self.hand_to_store(scope, text);
    }

    /// Whether the draft of `scope`, as it was last kept, is something else than `text`: for
    /// the next worker, or else by the store, as far as that was told of it. `unknown_differs`
    /// as in [`Self::write_draft`].
    pub(super) fn is_kept_otherwise(
        &self,
        scope: &Scope,
        text: &str,
        unknown_differs: bool,
    ) -> bool {
        // One the store refused is written again, whatever that is thought to hold.
        if self.drafts.unsaved.contains_key(scope) {
            return true;
        }
        let kept = self.offline_drafts.kept(self.user_id.as_deref(), scope);
        match kept.or_else(|| self.drafts.stored.get(scope)) {
            Some(kept) => kept != text,
            // Nothing is to go below the stored draft, which the user has not seen: it
            // stays, whatever they typed and deleted.
            None if !self.drafts.told.contains(scope) => !text.is_empty(),
            None => !text.is_empty() || unknown_differs || self.drafts.touched,
        }
    }

    /// Keeps `text`, the draft of `scope`, until there is a worker to take it.
    pub(super) fn record_offline(&mut self, scope: Scope, text: String) {
        let draft = OfflineDraft {
            text,
            below_stored: !self.drafts.told.contains(&scope),
        };
        self.note_unstored(&scope, &draft);
        let owner = self.user_id.as_deref();
        self.offline_drafts.record(owner, scope, draft);
    }

    /// Writes the stored draft of `scope`, which need not be the open one, its unsent
    /// text being `text` (with that of sends from there still out, `Drafts::to_store`).
    pub(super) fn write_draft_of(&mut self, scope: Scope, text: String) {
        let text = self.drafts.to_store(&scope, text);
        if !self.is_demo() && !self.worker_live() {
            // No worker to take it: kept with the drafts written while it is down, which
            // go to the store once a session is back and to disk at quit.
            self.record_offline(scope, text);
            return;
        }
        self.drafts.unsaved.remove(&scope);
        self.hand_to_store(scope, text);
    }

    /// The store does not hold `draft` of `scope` yet: what is kept for the next start has it
    /// until then. The terminal app keeps only drafts of its file so, and writes the others as it
    /// closes. A page of the browser has no time for that, so there it is every one
    /// (`reload.rs`).
    fn note_unstored(&mut self, scope: &Scope, draft: &OfflineDraft) {
        let owner = self.user_id.as_deref();
        let every = self.platform.is_browser();
        self.offline_drafts.note_in_file(owner, scope, draft, every);
    }

    /// Has the live worker store `text`, the draft of `scope`.
    pub(super) fn hand_to_store(&mut self, scope: Scope, text: String) {
        let owner = self.user_id.as_deref();
        self.offline_drafts.remove_scope_for(owner, &scope);
        let draft = OfflineDraft {
            text: text.clone(),
            below_stored: !self.drafts.told.contains(&scope),
        };
        self.note_unstored(&scope, &draft);
        let command = MatrixCmd::SaveDraft {
            room_id: scope.0.clone(),
            text: draft.text,
            below_stored: draft.below_stored,
            save: self.offline_drafts.next_save(&scope),
        };
        let command = match &scope.1 {
            Some(root) => MatrixCmd::InThread {
                root: root.clone(),
                command: Box::new(command),
            },
            None => command,
        };
        // Not through `send_matrix`: that addresses the open thread.
        if let Some(matrix) = &self.matrix {
            matrix.send(command);
        }
        // Written again after a crash, should the worker have dropped it.
        self.drafts.sent_by_us.insert(scope.clone(), Instant::now());
        self.drafts.stored.insert(scope, text);
    }

    /// The store refused the draft of a conversation: what it holds is not known any
    /// more, and the draft is written again after a pause (`retry_unsaved_drafts`). The
    /// text is where it was all along. The user is told, now and then. (If a later one is on
    /// its way, the answer to that counts.)
    pub(in crate::app) fn on_draft_not_saved(
        &mut self,
        room_id: String,
        thread: Option<String>,
        save: u64,
    ) {
        let scope = (room_id, thread);
        if !self.offline_drafts.was_last_save(&scope, save) || self.logged_out {
            return;
        }
        self.drafts.stored.remove(&scope);
        *self.drafts.refusals.entry(scope.clone()).or_default() += 1;
        self.drafts.unsaved.insert(scope, Instant::now());
        let tell = self
            .drafts
            .told_unsaved
            .is_none_or(|at| at.elapsed() >= TELL_UNSAVED_AGAIN);
        if tell {
            self.drafts.told_unsaved = Some(Instant::now());
            self.show_toast(
                "Could not store a draft: it is kept here and tried again, but would not \
                 survive a restart yet",
            );
        }
    }

    /// The store holds a draft as it was last handed over: what is kept for the next start is
    /// not needed for it any more.
    pub(in crate::app) fn on_draft_saved(
        &mut self,
        room_id: String,
        thread: Option<String>,
        save: u64,
    ) {
        let scope = (room_id, thread);
        if !self.offline_drafts.was_last_save(&scope, save) {
            return;
        }
        // (The file may be that of another account, which was logged in before.)
        let file_of = self.offline_drafts.applied_file_owner.as_deref();
        if self.user_id.is_none() || self.user_id.as_deref() == file_of {
            self.offline_drafts.no_wait_for(&scope);
        }
    }

    /// Writes again the drafts the store refused, once enough idle pauses (`wait`
    /// each) have passed: more after each refusal in a row (`RETRY_PAUSES`). Those of a
    /// room that is gone are let go.
    pub(super) fn retry_unsaved_drafts(&mut self, wait: Duration) {
        if self.drafts.unsaved.is_empty() {
            return;
        }
        let open = self.draft_scope();
        let due: Vec<Scope> = self
            .drafts
            .unsaved
            .iter()
            .filter(|(scope, at)| {
                let refusals = self.drafts.refusals.get(*scope).copied().unwrap_or(1);
                let pauses = RETRY_PAUSES[refusals.clamp(1, RETRY_PAUSES.len()) - 1];
                at.elapsed() >= wait.saturating_mul(pauses)
            })
            .map(|(scope, _)| scope.clone())
            .collect();
        for scope in due {
            if open.as_ref() == Some(&scope) {
                self.save_draft();
            } else if let Some(text) = self.waiting_draft(&scope) {
                // With the text of sends from there still out, which the store is to
                // keep until the send queue holds them.
                self.write_draft_of(scope, text);
            } else if !self
                .offline_drafts
                .waits_for_room(self.user_id.as_deref(), &scope)
            {
                self.drafts.unsaved.remove(&scope);
                self.drafts.refusals.remove(&scope);
            }
        }
    }

    /// The drafts the store has refused and not taken since, as they are now: nobody has them
    /// but the app.
    pub(super) fn refused_drafts(&self) -> Vec<(Scope, String)> {
        let open = self.draft_scope();
        let waits = self.user_id.as_deref();
        let waits = waits.and_then(|owner| self.offline_drafts.by_owner.get(owner));
        let refused = self.drafts.unsaved.keys();
        let each = refused.filter_map(|scope| {
            let text = if open.as_ref() == Some(scope) {
                Some(self.draft_text(scope))
            } else {
                self.waiting_draft(scope)
                    // Its room is not listed yet.
                    .or_else(|| waits?.pending_restore.get(scope).cloned())
            };
            Some((scope.clone(), text?))
        });
        each.collect()
    }

    /// Every tick: saves the draft once nothing was typed for `wait`.
    pub(in crate::app) fn save_idle_draft(&mut self, wait: Duration) {
        self.note_draft();
        if self.drafts.changed.is_some_and(|at| at.elapsed() >= wait) {
            self.save_draft();
        }
        self.retry_unsaved_drafts(wait);
    }

    /// A room is gone from the list (left, declined, or removed from it): nothing
    /// kept for its drafts stays, here or in the store. Should the room come back,
    /// it starts empty.
    pub(in crate::app) fn forget_room_drafts(&mut self, room_id: &str) {
        let mut threads = self.forget_thread_drafts(room_id);
        // Threads whose drafts are only in the store, as far as known.
        threads.extend(
            self.drafts
                .stored
                .keys()
                .filter(|(room, _)| room == room_id)
                .filter_map(|(_, thread)| thread.clone()),
        );
        threads.sort();
        threads.dedup();
        self.drafts.stored.retain(|(room, _), _| room != room_id);
        self.drafts
            .sent_by_us
            .retain(|(room, _), _| room != room_id);
        self.drafts.aside.retain(|(room, _), _| room != room_id);
        self.drafts.late.retain(|((room, _), _)| room != room_id);
        self.drafts
            .unseen_elsewhere
            .retain(|(room, _), _| room != room_id);
        // Nothing is written there any more: not again after a refusal, nor once a
        // send from there is queued (`waiting_draft` knows the room no more).
        self.drafts.unsaved.retain(|(room, _), _| room != room_id);
        self.drafts.refusals.retain(|(room, _), _| room != room_id);
        self.offline_drafts.no_answer_from(room_id);
        if let Some(user_id) = self.user_id.clone() {
            if self.offline_drafts.is_file_applied_for(&user_id) {
                let waits = &self.offline_drafts.file_waits;
                let gone = waits.keys().filter(|(room, _)| room == room_id);
                for scope in gone.cloned().collect::<Vec<_>>() {
                    self.offline_drafts.no_wait_for(&scope);
                }
            }
            if let Some(bucket) = self.offline_drafts.by_owner.get_mut(&user_id) {
                bucket.dirty.retain(|(room, _), _| room != room_id);
                bucket.resend_only.retain(|(room, _), _| room != room_id);
                bucket
                    .pending_restore
                    .retain(|(room, _), _| room != room_id);
            }
            self.offline_drafts.prune_owner(&user_id);
        }
        self.drafts.told.retain(|(room, _)| room != room_id);
        if matches!(&self.drafts.unseen, Some(unseen) if unseen.scope.0 == room_id) {
            self.drafts.unseen = None;
        }
        if matches!(&self.drafts.seen, Some(((room, _), _)) if room == room_id) {
            self.drafts.seen = None;
        }
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_some_and(|pending| pending.scope.0 == room_id)
        {
            self.fs_queries.pending_send = None;
        }
        self.forget_big_uploads(room_id);
        self.attach.forget_room_with(room_id, &self.big_uploads);
        self.forget_room_marks(room_id);
        self.send_matrix(MatrixCmd::ForgetDrafts {
            room_id: room_id.to_owned(),
            threads,
        });
    }
}

#[cfg(test)]
impl App {
    /// A draft of the conversation is handed over: the number that an answer to it has.
    pub(in crate::app) fn hand_over_for_test(
        &mut self,
        room_id: &str,
        thread: Option<&str>,
    ) -> u64 {
        let scope = (room_id.to_owned(), thread.map(str::to_owned));
        self.offline_drafts.next_save(&scope)
    }
}

#[cfg(test)]
mod tests;
