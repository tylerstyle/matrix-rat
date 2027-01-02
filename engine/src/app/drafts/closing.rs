//! The app is closed: the draft in the message box goes to the worker as its last work, or, if there
//! is none, with all others that nobody else has into `pending-drafts.json`.

use std::collections::hash_map::Entry;

use super::above;
#[cfg(not(target_family = "wasm"))]
use super::file::PendingDraftsLoad;
use super::file::{PendingDraft, PendingDraftsFile};
use super::offline::OfflineDraft;
use crate::app::App;
use crate::matrix::{MatrixCmd, holds};

impl App {
    /// The same as the app closes, once the worker has said its last: what the store has
    /// refused is not tried again, and the file holds it too.
    #[cfg(not(target_family = "wasm"))]
    pub fn take_pending_drafts_at_close(&mut self) -> Option<PendingDraftsFile> {
        if let Some(owner) = self.user_id.clone()
            && !self.logged_out
            && !self.offline_drafts.file_is_last
        {
            let refused = self.refused_drafts();
            let file = &self.offline_drafts;
            if !refused.is_empty() && (file.file_locked || file.is_file_late_for(&owner)) {
                tracing::warn!(
                    count = refused.len(),
                    "skipping pending offline drafts write because an existing drafts file is locked or did not answer"
                );
            }
            for (scope, text) in refused {
                let draft = OfflineDraft {
                    text: self.drafts.to_store(&scope, text),
                    below_stored: !self.drafts.told.contains(&scope),
                };
                self.offline_drafts
                    .keep_in_file(owner.clone(), scope, draft);
            }
        }
        self.take_pending_drafts_left()
    }

    /// Collects every unsent offline draft that has not yet been handed to a live
    /// `LoggedIn` worker (including drafts held across a login/reauth reset or edited
    /// while the worker was down). Returns `None` in demo mode, after an explicit logout,
    /// when the on-disk file is locked (newer version or unreadable), or when nothing
    /// needs persisting.
    pub fn take_unsaved_drafts_for_quit(&mut self) -> Option<PendingDraftsFile> {
        if self.is_demo() || self.explicit_logout {
            return None;
        }
        self.snapshot_open_draft_for_quit();
        if self.offline_drafts.file_locked {
            let count = self.offline_drafts.total_dirty();
            if count > 0 {
                tracing::warn!(
                    count,
                    "skipping pending offline drafts write because an existing drafts file is locked or unreadable"
                );
            }
            return None;
        }
        let quit_owner = self.offline_drafts.quit_owner(self.user_id.as_deref());
        // A file that was read and not merged is written anew also where this run has nothing
        // to write, or it goes: the next start would take it for newer than what this run has
        // stored.
        let read = self.offline_drafts.unmerged_file.take();
        let owner = quit_owner.or_else(|| read.as_ref().map(|(owner, _)| owner.clone()))?;
        let read = read.filter(|(file_owner, _)| *file_owner == owner);
        let was_read = read.is_some();
        if !was_read && self.offline_drafts.is_file_late_for(&owner) {
            tracing::warn!("skipping pending offline drafts write because the file did not answer");
            return None;
        }
        // (What waits for its room to be listed stays: the store may refuse it as the app
        // closes.)
        let bucket = self.offline_drafts.by_owner.get_mut(&owner);
        let (mut dirty, resend_only) = bucket.map_or_else(Default::default, |bucket| {
            (
                std::mem::take(&mut bucket.dirty),
                std::mem::take(&mut bucket.resend_only),
            )
        });
        self.offline_drafts.clear_owner_if_empty();
        // What was in the file and is not in the store yet, as it is now.
        if self.offline_drafts.is_file_applied_for(&owner) {
            for (scope, draft) in std::mem::take(&mut self.offline_drafts.file_waits) {
                dirty.entry(scope).or_insert(draft);
            }
        }
        // The file as read but not merged: what it holds goes above what this run wrote, as
        // where it is merged.
        if let Some((_, mut file_drafts)) = read {
            self.offline_drafts
                .without_what_was_told(&owner, &mut file_drafts);
            for draft in file_drafts {
                let PendingDraft {
                    room_id,
                    thread,
                    text,
                    below_stored,
                } = draft;
                let scope = (room_id, thread);
                if scope.0.is_empty() {
                    continue;
                }
                let below_stored = below_stored || self.offline_drafts.may_have_its_own(&scope);
                // This run's own draft there is in the store by now, and is not written in
                // plain text: it stays, and the file's goes below it.
                let ours =
                    resend_only.contains_key(&scope) || self.drafts.sent_by_us.contains_key(&scope);
                match dirty.entry(scope) {
                    Entry::Occupied(mut written) => {
                        let written = written.get_mut();
                        if !holds(&written.text, &text) {
                            written.text = above(&text, &written.text);
                        }
                        written.below_stored &= below_stored;
                    }
                    Entry::Vacant(_) if ours && text.trim().is_empty() => {}
                    Entry::Vacant(free) => {
                        let below_stored = below_stored || ours;
                        free.insert(OfflineDraft { text, below_stored });
                    }
                }
            }
        }
        if dirty.is_empty() && !was_read {
            return None;
        }
        // The file is what is written now, whatever it was to become, and whosever it was: it
        // changes once more only for what the store says as the app closes. With nothing to
        // write it goes then ([`Self::take_pending_drafts_at_close`]).
        self.offline_drafts.applied_file_owner = Some(owner.clone());
        self.offline_drafts.file_waits = dirty.clone();
        self.offline_drafts.file_changed = dirty.is_empty();
        self.offline_drafts.file_is_last =
            !self.worker_live() || self.user_id.as_ref() != Some(&owner);
        (!dirty.is_empty()).then(|| PendingDraftsFile::new(owner, dirty))
    }

    /// The account whose `pending-drafts.json` a quit would write over unread, or leave with
    /// drafts that the next start would take for newer than those this run has stored: its
    /// file was neither merged in this run nor read and kept (`unmerged_file`). One that was
    /// late is left to the next start if this run has stored nothing (`slow_file.rs`). The terminal
    /// shell reads the file first and hands it over
    /// ([`Self::drafts_file_was_read_at_quit`]), so that a quit never loses what an earlier
    /// run left there, nor what this one wrote.
    #[cfg(not(target_family = "wasm"))]
    pub fn pending_drafts_to_read_before_quit(&mut self) -> Option<String> {
        if self.is_demo() || self.explicit_logout || self.offline_drafts.file_locked {
            return None;
        }
        // Read while there was no worker, which is back: it goes to the store.
        if self.worker_live()
            && let Some((owner, drafts)) = self.offline_drafts.unmerged_file.take()
            && !self.restore_and_flush_pending_drafts(&owner, drafts.clone())
        {
            self.offline_drafts.unmerged_file = Some((owner, drafts));
        }
        self.snapshot_open_draft_for_quit();
        if self.texts_out() {
            // (Once the send queue has such a message, its text goes from the store.)
            let owner = self.user_id.as_deref();
            self.offline_drafts.stores_without_file(owner);
        }
        let file = &self.offline_drafts;
        let quit_owner = file.quit_owner(self.user_id.as_deref());
        let owner = quit_owner.or_else(|| file.due_at_quit().cloned())?;
        let held = file.unmerged_file.as_ref();
        let held = held.is_some_and(|(file_owner, _)| *file_owner == owner);
        // (For a login that the app has not heard of: there was none.)
        let is_read = file.file_read_for.as_ref() == Some(&owner) && !file.is_file_late_for(&owner);
        (!held && !is_read && !file.is_file_applied_for(&owner)).then_some(owner)
    }

    /// `pending-drafts.json` was read for `owner` before the app closes
    /// ([`Self::pending_drafts_to_read_before_quit`]). `None`: it did not answer in time. Then it is
    /// left as it is, and so is one of a later version: what nobody has read is not written over.
    #[cfg(not(target_family = "wasm"))]
    pub fn drafts_file_was_read_at_quit(&mut self, owner: &str, loaded: Option<PendingDraftsLoad>) {
        match loaded {
            Some(PendingDraftsLoad::Ready(drafts)) => {
                self.offline_drafts.clear_file_locked();
                self.keep_unmerged_pending_drafts(owner, drafts);
            }
            // Nothing of this account's is there (any more).
            Some(
                PendingDraftsLoad::Missing
                | PendingDraftsLoad::OtherOwner
                | PendingDraftsLoad::DamagedSetAside,
            ) => {
                self.offline_drafts.clear_file_locked();
                self.offline_drafts.file_is_not_late_for(owner);
            }
            Some(PendingDraftsLoad::Locked) => {
                self.offline_drafts.mark_file_locked();
                self.offline_drafts.file_is_not_late_for(owner);
            }
            None => self.offline_drafts.file_is_late_for(owner),
        }
    }

    /// Takes `pending-drafts.json` as read at quit for `owner`
    /// ([`Self::pending_drafts_to_read_before_quit`]): merged as at any other time if there is
    /// a worker to store it, else kept for the quit write.
    #[cfg(not(target_family = "wasm"))]
    fn keep_unmerged_pending_drafts(&mut self, owner: &str, drafts: Vec<PendingDraft>) {
        if self.worker_live() && self.is_account(owner) {
            self.restore_and_flush_pending_drafts(owner, drafts);
        } else if !owner.is_empty() {
            self.offline_drafts.unmerged_file = Some((owner.to_owned(), drafts));
        }
    }

    /// The open conversation's draft as it is now goes to the store, or while there is no
    /// worker into the offline drafts, which a quit writes. So do the drafts the store has
    /// refused: nobody else has them.
    fn snapshot_open_draft_for_quit(&mut self) {
        self.save_draft();
        // Also capture any non-empty open draft that hasn't been touched since before the
        // crash if it was never confirmed stored.
        if !self.worker_live()
            && let Some(scope) = self.draft_scope()
        {
            let text = self.draft_text(&scope);
            let owner = self.user_id.as_deref();
            if !text.is_empty()
                && !self.offline_drafts.dirty_contains(owner, &scope)
                && self.drafts.stored.get(&scope).map(String::as_str) != Some(text.as_str())
            {
                self.record_offline(scope, text);
            }
        }
        for (scope, text) in self.refused_drafts() {
            let text = self.drafts.to_store(&scope, text);
            self.record_offline(scope, text);
        }
    }

    /// The last words to the worker when the app quits: the open draft, then the
    /// order to stop. The worker takes them in this order. Also drops the UI's copy of
    /// the command sender so the channel can close without dropping `App` (and its
    /// temporary voice/picture files) before the worker finishes reading them.
    pub fn shut_down_worker(&mut self) {
        if self.worker_live() {
            self.save_draft();
        }
        self.send_matrix(MatrixCmd::Shutdown);
        self.matrix = None;
    }

    /// Stops the worker immediately after losing session ownership (takeover after
    /// freeze or fatal JS trap): arms the write fence and sends
    /// [`MatrixCmd::Abandon`] WITHOUT saving drafts, uploads, or tokens.
    pub fn abandon_worker(&mut self) {
        if let Some(matrix) = self.matrix.take() {
            matrix.abandon();
        }
    }
}

#[cfg(test)]
mod tests;
