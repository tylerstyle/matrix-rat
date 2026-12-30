//! What an earlier run left in `pending-drafts.json` comes back into the conversations and into the
//! store. A draft stays in the file until the store has said that it holds it, and none goes over
//! what the user has written since.

use super::above;
use super::aside::starts_with_slash;
use super::file::PendingDraft;
#[cfg(not(target_family = "wasm"))]
use super::file::PendingDraftsFile;
use super::offline::OfflineDraft;
use crate::app::attach::Scope;
use crate::app::{App, ComposeMode};
use crate::matrix::holds;

impl App {
    /// Whether `user_id` is still who is logged in. The drafts file is read for an account, and by
    /// the time it answers the session may be over: nothing of it is for the next one then.
    pub(in crate::app) fn is_account(&self, user_id: &str) -> bool {
        self.user_id.as_deref() == Some(user_id)
    }

    /// Merges the drafts of `pending-drafts.json` for `user_id`, each where the draft of its
    /// conversation is ([`Self::merge_file_draft`]), and hands them to the live worker.
    /// Checks liveness and matching user before merging, and refuses to merge a file twice in
    /// one run. True if it was merged. Each stays in the file until the store has said that
    /// it holds it ([`Self::take_pending_drafts_left`]).
    pub fn restore_and_flush_pending_drafts(
        &mut self,
        user_id: &str,
        drafts: Vec<PendingDraft>,
    ) -> bool {
        if self.is_demo() || user_id.is_empty() || self.offline_drafts.is_file_applied_for(user_id)
        {
            return false;
        }
        if !self.worker_live() || !self.is_account(user_id) {
            // Re-queue for when this account's worker becomes live again. What was read is
            // kept: a quit before then writes it back with this run's edits instead of over
            // it.
            if self.is_account(user_id) {
                #[cfg(not(target_family = "wasm"))]
                {
                    self.pending_drafts_load_user = Some(user_id.to_owned());
                }
                self.offline_drafts.unmerged_file = Some((user_id.to_owned(), drafts));
            }
            return false;
        }
        // What this run wrote without a worker goes to that first: the file's go above it.
        self.flush_offline_drafts();
        self.offline_drafts.unmerged_file = None;
        self.offline_drafts.file_waits.clear();
        self.offline_drafts.applied_file_owner = Some(user_id.to_owned());
        let in_file = drafts.len();
        // It speaks of a store that is gone: a run that is killed before the new one has these
        // must not leave it so to the next.
        let outdated = drafts.iter().any(|draft| {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            !draft.below_stored && self.offline_drafts.is_new(&scope)
        });
        for draft in drafts {
            if !draft.room_id.is_empty() {
                let scope = (draft.room_id, draft.thread);
                let draft = OfflineDraft {
                    text: draft.text,
                    below_stored: draft.below_stored,
                };
                self.merge_file_draft(user_id, scope, draft);
            }
        }
        self.offline_drafts.no_file_due();
        let waits = self.offline_drafts.file_waits.len();
        self.offline_drafts.file_changed = waits == 0 || waits < in_file || outdated;
        true
    }

    /// Puts `draft`, which an earlier run left in the drafts file, where the draft of its
    /// conversation is, and into the store. The user has not seen it in this run, so nothing
    /// of it is lost, nor of what they wrote meanwhile: it goes above that, as a stored
    /// draft does that comes late ([`Self::on_stored_draft`]). Only what the store held as
    /// the file was written, and nobody has touched since, gives way to it: it is what the
    /// user made of that. (`draft.below_stored`: they had not seen it, and both stay.)
    fn merge_file_draft(&mut self, owner: &str, scope: Scope, draft: OfflineDraft) {
        let OfflineDraft { text, below_stored } = draft;
        if self.offline_drafts.was_stored_before(owner, &scope, &text) {
            return;
        }
        let open = self.draft_scope().as_ref() == Some(&scope);
        if open {
            self.note_draft();
        }
        let older = self.take_untouched(&scope, open);
        let kept = &self.offline_drafts;
        let text = kept.with_file(owner, &scope, &older, text, below_stored);
        let below_stored = below_stored || kept.stays_below(owner, &scope, &text);
        if !below_stored {
            // The store's was in view as it was written. It may be on its way here.
            self.drafts.told.insert(scope.clone());
        }
        let now = if open {
            if !holds(&self.draft_text(&scope), &text) {
                self.merge_saved_draft(&scope, &text, false);
            }
            let now = self.draft_text(&scope);
            self.drafts.seen = Some((scope.clone(), now.clone()));
            self.drafts.changed = None;
            now
        } else if let Some(waiting) = self.waiting_draft(&scope) {
            match text.trim().is_empty() || holds(&waiting, &text) {
                true => waiting,
                false => self.put_unseen_elsewhere(&scope, &text, Some(0)),
            }
        } else {
            // Its room is not listed yet: it is put there once it is.
            let bucket = self.offline_drafts.by_owner.entry(owner.to_owned());
            let pending = &mut bucket.or_default().pending_restore;
            let written = pending.entry(scope.clone()).or_default();
            if !holds(written, &text) {
                *written = above(&text, written);
            }
            written.clone()
        };
        let kept = OfflineDraft {
            text: now.clone(),
            below_stored,
        };
        self.offline_drafts.file_waits.insert(scope.clone(), kept);
        self.write_draft_of(scope, now);
    }

    /// Takes out of the conversation `scope` the draft the store held, as far as this run has
    /// left it as it came: all that is there, or the part the user has not had a look at,
    /// above what they wrote. Empty if it is not there, or no more as it came. (Behind a
    /// command or an edit it stays: the user gets both back.)
    pub(super) fn take_untouched(&mut self, scope: &Scope, open: bool) -> String {
        let ours = self.drafts.sent_by_us.contains_key(scope) || (open && self.drafts.touched);
        let kept = &self.offline_drafts;
        let owner = self.user_id.as_deref().unwrap_or_default();
        // (While it refuses what it was given, what it said to hold is older than that.)
        let refused = self.drafts.unsaved.contains_key(scope);
        let stored = match self.drafts.stored.get(scope).filter(|_| !refused) {
            // (Or what they wrote is gone again.)
            Some(stored) if !ours || kept.is_as_told(owner, scope, stored) => stored.clone(),
            Some(_) => String::new(),
            // The store refused it since.
            None => kept.as_told(owner, scope),
        };
        if !open {
            if stored.is_empty() {
                return stored;
            }
            let listed = self.rooms.iter().any(|room| room.id == scope.0);
            let waiting = if listed {
                self.waiting_text(scope)
            } else {
                // It waits for its room to be listed.
                let owner = self.user_id.as_deref().unwrap_or_default();
                let kept = self.offline_drafts.by_owner.get_mut(owner);
                kept.and_then(|kept| kept.pending_restore.get_mut(scope))
            };
            return match waiting {
                Some(waiting) if *waiting == stored => std::mem::take(waiting),
                _ => String::new(),
            };
        }
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return String::new();
        }
        let text = self.composer.text();
        if !stored.is_empty() && text == stored {
            self.drafts.unseen = None;
            self.take_top_of_composer(stored.len());
            return stored;
        }
        let there = self.unseen_draft_in_composer().is_some();
        let Some(unseen) = self.drafts.unseen.as_mut().filter(|_| there) else {
            return String::new();
        };
        // Written on right behind it, it is the user's. (What else is unseen below it stays.)
        let len = std::mem::take(&mut unseen.stored);
        let below = &text[len..];
        // (Nor does a command below it become one that stands alone.)
        if len == 0 || !(below.is_empty() || below.starts_with("\n\n")) || starts_with_slash(below)
        {
            return String::new();
        }
        let older = text[..len].to_owned();
        let rest = unseen.text[len..].strip_prefix("\n\n");
        let rest = rest.unwrap_or_default().to_owned();
        if rest.is_empty() {
            self.drafts.unseen = None;
        } else {
            unseen.text = rest;
        }
        self.take_top_of_composer(len);
        older
    }

    /// Marks the on-disk `pending-drafts.json` as locked (e.g. written by a newer version,
    /// timed out while reading, or unable to be moved aside) so quitting will not
    /// overwrite it.
    pub fn mark_pending_drafts_file_locked(&mut self) {
        self.offline_drafts.mark_file_locked();
    }

    /// `user_id`, who has logged in, has no `pending-drafts.json`. (If another account has
    /// logged in since, its file is still to be read.)
    #[cfg(not(target_family = "wasm"))]
    pub fn no_pending_drafts_file(&mut self, user_id: &str) {
        if self.offline_drafts.file_due.as_deref() == Some(user_id) {
            self.offline_drafts.clear_file_locked();
            self.offline_drafts.no_file_due();
        }
    }

    /// What `pending-drafts.json` is to hold from now on, once for each change: the drafts of
    /// it that the store has not said it holds, as they are now. Without any it can go. (One
    /// that stayed there though it is stored would be put over what became of it, if this run
    /// is killed.) Never while the file there is one that is left alone. It is asked for once
    /// the change before is done.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_left(&mut self) -> Option<PendingDraftsFile> {
        self.offline_drafts.file_is_written = false;
        let changed = std::mem::take(&mut self.offline_drafts.file_changed);
        if !changed || self.offline_drafts.file_locked {
            return None;
        }
        let owner = self.offline_drafts.applied_file_owner.clone()?;
        self.offline_drafts.file_is_written = true;
        let left = self.offline_drafts.file_waits.clone();
        Some(PendingDraftsFile::new(owner, left))
    }

    /// Clears a prior lock once `pending-drafts.json` is readable again.
    pub fn clear_pending_drafts_file_locked(&mut self) {
        self.offline_drafts.clear_file_locked();
    }
}

#[cfg(test)]
mod tests;
