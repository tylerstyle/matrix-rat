//! Where the app itself knows of a draft, or knows that there is none any more. The questions before a
//! logout and before a room is left count these, and ask the worker only for all the others
//! (`app::queued`).
//!
//! All places where a draft can lie are named here, once: [`App::where_drafts_lie`] has those of a
//! running session, [`OfflineDrafts::all_kept`] what is kept from one session to the next. Both take
//! apart what they look into, field by field: whoever adds a field has to say here whether it holds a
//! draft that nobody else has.

use std::collections::{HashMap, HashSet};

use super::offline::OwnerOfflineDrafts;
use super::{App, Drafts, OfflineDrafts, Scope};

impl OfflineDrafts {
    /// What is kept of the drafts of `owner` for the store of the next session, as
    /// [`App::drafts_here`] says it.
    pub(super) fn there(&self, owner: &str) -> impl Iterator<Item = (Scope, bool)> {
        let kept = self.by_owner.get(owner).into_iter();
        let kept = kept.flat_map(|kept| kept.resend_only.iter().chain(&kept.dirty));
        kept.filter_map(|(scope, draft)| {
            let is_one = !draft.text.trim().is_empty();
            (is_one || !draft.below_stored).then(|| (scope.clone(), is_one))
        })
    }

    /// All that is kept of the drafts of `owner`: that, what waits for its room to be listed, and
    /// what was read of the drafts file while there was no worker to give it to. (What
    /// `file_waits` has is in one of these or in its conversation, too.)
    fn all_kept(&self, owner: &str) -> HashMap<Scope, bool> {
        // (One that is in both was changed since: the last word is in `dirty`, and comes last.)
        let mut all: HashMap<Scope, bool> = self.there(owner).collect();
        let is_one = |text: &str| !text.trim().is_empty();
        if let Some(kept) = self.by_owner.get(owner) {
            let OwnerOfflineDrafts {
                // Both are in `there`.
                dirty: _,
                resend_only: _,
                pending_restore,
            } = kept;
            let waits = pending_restore.iter().filter(|(_, text)| is_one(text));
            all.extend(waits.map(|(scope, _)| (scope.clone(), true)));
        }
        let read = self.unmerged_file.iter().filter(|(of, _)| of == owner);
        let read = read.flat_map(|(_, drafts)| drafts);
        let read = read.filter(|draft| is_one(&draft.text));
        all.extend(read.map(|draft| ((draft.room_id.clone(), draft.thread.clone()), true)));
        all
    }
}

impl App {
    /// The conversations where the app has a draft, or may know that there is none. (Some of them
    /// have none, and what is kept for the next session is not in it.)
    fn where_drafts_lie(&self) -> HashSet<Scope> {
        let Drafts {
            aside,
            // Of a text that is with the worker the store has a draft from here.
            handed,
            // The store was heard there.
            told,
            // The store does not take it.
            unsaved,
            // These are in the store, or came from there: the worker says so.
            stored: _,
            sent_by_us: _,
            late: _,
            // The draft in the message box, which is asked for below.
            seen: _,
            touched: _,
            changed: _,
            edited: _,
            // What the user has not looked at of a draft that is in its conversation.
            unseen: _,
            unseen_elsewhere: _,
            // No drafts.
            sends: _,
            hands: _,
            refusals: _,
            told_unsaved: _,
            discarded: _,
        } = &self.drafts;
        let whole = |room: &String| (room.clone(), None);
        let rooms = self.rooms.iter().filter(|room| !room.draft.is_empty());
        let mut all: HashSet<Scope> = rooms.map(|room| whole(&room.id)).collect();
        // A room that was replaced is gone from these with what is written there.
        all.extend(self.left_out_drafts().map(whole));
        let threads = self.threads.drafts.keys().cloned();
        all.extend(threads.map(|(room, root)| (room, Some(root))));
        all.extend(aside.keys().cloned());
        all.extend(self.attach.stashes().cloned());
        all.extend(handed.values().map(|sent| sent.scope.clone()));
        all.extend(told.iter().cloned());
        all.extend(unsaved.keys().cloned());
        // The message box, and the room beside the thread that is open.
        if let Some(open) = self.draft_scope() {
            all.insert(whole(&open.0));
            all.insert(open);
        }
        all
    }

    /// What the app knows of drafts by itself: for each conversation where it has one, or has
    /// seen what the store had, whether there is one now. Elsewhere the store knows better.
    /// `ended`: the account whose session ended, at the login screen.
    pub(crate) fn drafts_here(&self, ended: Option<&str>) -> Vec<(Scope, bool)> {
        let owner = ended.or(self.user_id.as_deref());
        let kept = owner.map(|owner| self.offline_drafts.all_kept(owner));
        let kept = kept.unwrap_or_default();
        if ended.is_some() {
            return kept.into_iter().collect();
        }
        let open = self.draft_scope();
        let mut all = self.where_drafts_lie();
        all.extend(kept.keys().cloned());
        let all = all.into_iter().filter_map(|scope| {
            // (`None`: its room is not at hand.)
            let text = match open.as_ref() == Some(&scope) {
                true => Some(self.draft_text(&scope)),
                false => self.waiting_draft(&scope),
            };
            let is_written = text.as_ref().is_some_and(|text| !text.trim().is_empty());
            let is_one = is_written || kept.get(&scope) == Some(&true);
            // Without one here, the store may have one that is still on its way. But of a text that
            // is with the worker the store has it from here, until the send queue does
            // (`Drafts::to_store`): that is a message, which nobody is to count twice.
            let was_heard =
                |scope| self.drafts.told.contains(scope) || self.drafts.unsaved.contains_key(scope);
            let knows = kept.contains_key(&scope)
                || self.drafts.held_text(&scope).is_some()
                || (text.is_some() && was_heard(&scope));
            (is_one || knows).then_some((scope, is_one))
        });
        all.collect()
    }
}

#[cfg(test)]
mod tests;
