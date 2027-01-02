//! The drafts that an earlier run has left are read before the app hears of a login, and the login
//! puts them where they belong. So nothing of this run gets into the store before them: no draft
//! that a text of the file would take the place of, and, if this run is killed in its first
//! moments, none that the file knows nothing of.
//!
//! The terminal shell keeps [`MatrixEvent::LoggedIn`], and all that comes after it, until it has read
//! `pending-drafts.json` for that account ([`App::drafts_file_before`],
//! [`App::drafts_file_was_read`]). That takes a moment, and has a limit. A page of the browser has
//! read what the page before it left as it began (`reload.rs`).

use crate::app::App;
#[cfg(not(target_family = "wasm"))]
use crate::matrix::MatrixEvent;

#[cfg(not(target_family = "wasm"))]
use super::PendingDraftsLoad;

impl App {
    /// The account that `event` logs in, if the app is to have its `pending-drafts.json` before it
    /// hears of that. Each login has it read anew, until there was something in it.
    #[cfg(not(target_family = "wasm"))]
    pub fn drafts_file_before<'a>(&self, event: &'a MatrixEvent) -> Option<&'a str> {
        let MatrixEvent::LoggedIn { user_id } = event else {
            return None;
        };
        let file = &self.offline_drafts;
        let is_read = file.file_read_for.as_ref() == Some(user_id);
        (!is_read && !file.is_file_applied_for(user_id) && !self.is_demo()).then_some(user_id)
    }

    /// `pending-drafts.json` was read for `user_id`, of whose login the app hears next. `None`: it
    /// did not answer in time (`slow_file.rs`). Such a file, and one of a later version, is left as
    /// it is.
    #[cfg(not(target_family = "wasm"))]
    pub fn drafts_file_was_read(&mut self, user_id: &str, loaded: Option<PendingDraftsLoad>) {
        let is_logged_out = self.explicit_logout;
        let file = &mut self.offline_drafts;
        file.file_read_for = Some(user_id.to_owned());
        match loaded {
            // (They have logged out since, and it goes.)
            Some(PendingDraftsLoad::Ready(drafts)) if !is_logged_out => {
                file.clear_file_locked();
                file.unmerged_file = Some((user_id.to_owned(), drafts));
            }
            Some(
                PendingDraftsLoad::Ready(_)
                | PendingDraftsLoad::Missing
                | PendingDraftsLoad::OtherOwner
                | PendingDraftsLoad::DamagedSetAside,
            ) => {
                file.clear_file_locked();
                file.file_is_not_late_for(user_id);
                file.no_file_due();
            }
            Some(PendingDraftsLoad::Locked) => {
                file.mark_file_locked();
                file.file_is_not_late_for(user_id);
                file.file_due_for(user_id);
            }
            None => {
                file.file_is_late_for(user_id);
                file.file_due_for(user_id);
            }
        }
    }

    /// Somebody has logged in: what was read for them goes into the conversations and to the store,
    /// with what was kept here without a worker. True if that was done: it is for the first login
    /// of an account only.
    pub(in crate::app) fn take_in_what_was_read(&mut self) -> bool {
        let Some(user_id) = self.user_id.clone() else {
            return false;
        };
        let read = self.offline_drafts.unmerged_file.take();
        let theirs = read.filter(|(owner, _)| *owner == user_id);
        let drafts = match theirs {
            Some((_, drafts)) => drafts,
            // What a page left for somebody else is let go of.
            None if self.platform.is_browser() => Vec::new(),
            None => return false,
        };
        let is_done = self.restore_and_flush_pending_drafts(&user_id, drafts);
        // What is there is written anew, or goes.
        self.offline_drafts.file_changed |= is_done && self.platform.is_browser();
        is_done
    }
}

#[cfg(test)]
mod tests;
