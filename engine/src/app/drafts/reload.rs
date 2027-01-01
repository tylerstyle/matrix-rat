//! What a page of the browser app leaves for the next one. A page that is loaded again, or closed, is
//! gone within milliseconds, and the store may not have done its last write by then. So the drafts
//! that the store has not said it holds are written down as the page goes: as the terminal app does
//! it as it closes, but into the browser's storage, which takes them at once
//! (`web/src/drafts_left.rs`).
//!
//! The form is that of `pending-drafts.json` (`file.rs`), and they come back by the same way
//! (`from_file.rs`), as soon as their account is logged in. A page that has not come that far knows
//! nothing of them yet, and leaves them as they are. They are not needed any more once the store has
//! taken them.

use super::file::{Content, MAX_DRAFTS, PendingDraft, PendingDraftsFile, content_of};
use crate::app::App;

/// The most bytes that a page leaves, and that are read: the browser has some 5 MB for all that is
/// kept there, and writes it while the page goes.
const MAX_BYTES: usize = 1024 * 1024;

impl App {
    /// Takes `left`, which the page before this one left, for the login that is to come. False if
    /// it cannot be read: damaged, of a later version, or far too long.
    pub fn keep_what_a_page_left(&mut self, left: &str) -> bool {
        if left.len() > MAX_BYTES {
            return false;
        }
        let Content::Whole(mut file) = content_of(left.as_bytes()) else {
            return false;
        };
        file.drafts.retain(|draft| !draft.room_id.is_empty());
        file.drafts.truncate(MAX_DRAFTS);
        self.offline_drafts.unmerged_file = Some((file.owner, file.drafts));
        true
    }

    /// Somebody has logged in, in the browser: what a page left goes into the conversations and to
    /// the store if it is theirs, and is let go of if not. So does what was kept here without a
    /// worker. True if that was done: it is for the first login of an account only.
    pub(in crate::app) fn take_in_what_a_page_left(&mut self) -> bool {
        let user_id = self.user_id.clone();
        let Some(user_id) = user_id.filter(|_| self.platform.is_browser()) else {
            return false;
        };
        let left = self.offline_drafts.unmerged_file.take();
        let theirs = left.filter(|(owner, _)| *owner == user_id);
        let drafts = theirs.map_or_else(Vec::new, |(_, drafts)| drafts);
        let is_done = self.restore_and_flush_pending_drafts(&user_id, drafts);
        // What is there is written anew, or goes.
        self.offline_drafts.file_changed |= is_done;
        is_done
    }

    /// What is to be left now, if that has changed since a page left something
    /// ([`Self::take_pending_drafts_left`]), as [`Self::drafts_of_a_page_that_goes`] says it.
    pub fn take_what_still_waits(&mut self) -> Option<Vec<String>> {
        let left = self.take_pending_drafts_left()?;
        Some(self.to_leave(left))
    }

    /// What a page leaves that goes now: the drafts that the store has not said it holds, as a
    /// text, and after it a shorter one in case there is no room for that. Without any, nothing is
    /// to be left. `None` where nobody is logged in: what is there stays as it is. What is being
    /// written goes to the store first, and so belongs to them as it is now.
    pub fn drafts_of_a_page_that_goes(&mut self) -> Option<Vec<String>> {
        let owner = self.user_id.clone()?;
        if !self.offline_drafts.is_file_applied_for(&owner) {
            return None;
        }
        self.flush_draft();
        let waits = self.offline_drafts.file_waits.clone();
        Some(self.to_leave(PendingDraftsFile::new(owner, waits)))
    }

    /// `left` as far as there is room for it, the draft of the open conversation before all others;
    /// and that one alone, if there are others.
    fn to_leave(&self, left: PendingDraftsFile) -> Vec<String> {
        let open = self.draft_scope();
        let is_open = |draft: &PendingDraft| {
            let open = open.as_ref();
            open.is_some_and(|(room, thread)| draft.room_id == *room && draft.thread == *thread)
        };
        let Ok((fits, left_out)) = left.split(MAX_BYTES, is_open) else {
            return Vec::new();
        };
        if !left_out.drafts.is_empty() {
            let count = left_out.drafts.len();
            tracing::warn!(count, "no room for all drafts that are not stored yet");
        }
        let mut alone = fits.clone();
        alone.drafts.retain(is_open);
        let has_others = alone.drafts.len() < fits.drafts.len();
        let some = [Some(fits), has_others.then_some(alone)]
            .into_iter()
            .flatten();
        let some = some.filter(|file| !file.drafts.is_empty());
        some.filter_map(|file| serde_json::to_string(&file).ok())
            .collect()
    }
}

#[cfg(test)]
mod tests;
