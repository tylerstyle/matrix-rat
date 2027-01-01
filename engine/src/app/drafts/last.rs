//! The last drafts of a session that the server has ended, as the app sees to them. The store of
//! that session may lack what was typed or sent just before. So the app tells the worker the last
//! it has of each draft, and lets go of those the store has for certain: these come back from
//! there after the next login. The rest the app keeps and stores itself then.
//!
//! The worker's half of it is `matrix::ended` and `matrix::drafts::last`.

use std::collections::HashMap;

use super::{App, OfflineDrafts, Scope};
use crate::matrix::{LastDraft, MatrixCmd, holds};

impl OfflineDrafts {
    /// The conversations of `owner` whose draft is kept as sent or deleted, and whether they
    /// were not told what the store held.
    pub(super) fn gone(&self, owner: &str) -> Vec<(Scope, bool)> {
        let kept = self.by_owner.get(owner).into_iter();
        let kept = kept.flat_map(|kept| kept.dirty.iter().chain(&kept.resend_only));
        let gone = kept.filter(|(_, draft)| draft.text.is_empty());
        gone.map(|(scope, draft)| (scope.clone(), draft.below_stored))
            .collect()
    }

    /// The store of the session of `owner` that has ended has the drafts of `places` as it was
    /// given them, and the next session gets them from there: from now on it is the only one that
    /// has them. (Kept here as well, a text would have two owners. As soon as the user changed one
    /// of the two, nobody could tell any more that it is the same.) What is kept of these places
    /// since, or beside that, stays, below it. Gives where there was a draft, or none.
    pub(super) fn let_go(&mut self, owner: &str, places: Vec<Scope>) -> Vec<(Scope, bool)> {
        let given = self.given.as_mut().filter(|(of, _)| of == owner);
        let Some((_, given)) = given else {
            return Vec::new();
        };
        let taken = places.into_iter();
        let taken = taken.filter_map(|scope| Some((given.remove(&scope)?, scope)));
        let taken: Vec<(String, Scope)> = taken.collect();
        let there: HashMap<Scope, bool> = self.there(owner).collect();
        let file = self.is_file_applied_for(owner);
        let mut came_back = Vec::new();
        for (text, scope) in &taken {
            if let Some(kept) = self.by_owner.get_mut(owner) {
                for drafts in [&mut kept.dirty, &mut kept.resend_only] {
                    if drafts.get(scope).is_some_and(|draft| draft.text == *text) {
                        drafts.remove(scope);
                    }
                }
                let waits = kept.pending_restore.get(scope);
                if waits.is_some_and(|waits| holds(text, waits)) {
                    kept.pending_restore.remove(scope);
                }
            }
            if let Some(draft) = self.file_waits.get_mut(scope).filter(|_| file)
                // (Or the store has it with more above it: a draft that was told since.)
                && let Some(rest) = without(&draft.text, text)
                    .or_else(|| holds(text, &draft.text).then_some(""))
            {
                if rest.is_empty() {
                    self.file_waits.remove(scope);
                } else {
                    // (In the place of the other it would be all that is left.)
                    draft.below_stored = true;
                    draft.text = rest.to_owned();
                }
                self.file_changed = true;
            }
            // (Only a draft that nobody has touched may still give way to that of the file. Where the
            // last was no text nothing came, and the file still speaks of what the store has.)
            let untouched =
                || *text == self.as_told(owner, scope) && self.is_as_told(owner, scope, text);
            if !text.is_empty() && !untouched() {
                came_back.push(scope.clone());
            }
        }
        self.prune_owner(owner);
        self.drafts_came_back(came_back);
        let there = taken.into_iter().filter_map(|(_, scope)| {
            let is_one = *there.get(&scope)?;
            Some((scope, is_one))
        });
        there.collect()
    }
}

/// `whole` without the draft `text`, which is all of it, or its first or last paragraphs: as the
/// app is closed, a text that only the drafts file had is put above or below the draft there is
/// (`App::take_unsaved_drafts_for_quit`). `None` if it is not there.
fn without<'a>(whole: &'a str, text: &str) -> Option<&'a str> {
    if whole == text {
        return Some("");
    }
    if text.is_empty() {
        return None;
    }
    let above = whole.strip_suffix(text);
    let above = above.and_then(|above| above.strip_suffix("\n\n"));
    above.or_else(|| whole.strip_prefix(text)?.strip_prefix("\n\n"))
}

impl App {
    /// What is kept of the drafts of `owner`, and those that are `gone`
    /// ([`OfflineDrafts::gone`]).
    pub(super) fn last_drafts(&self, owner: &str, gone: Vec<(Scope, bool)>) -> Vec<LastDraft> {
        let last = |scope: &Scope, text: String, below_stored| LastDraft {
            room_id: scope.0.clone(),
            thread: scope.1.clone(),
            text,
            below_stored,
        };
        let mut all = Vec::new();
        if let Some(kept) = self.offline_drafts.by_owner.get(owner) {
            // (One that is in both was changed since: the last word is in `dirty`.)
            let others = kept.resend_only.iter();
            let others = others.filter(|(scope, _)| !kept.dirty.contains_key(*scope));
            let kept = kept.dirty.iter().chain(others);
            all.extend(kept.map(|(scope, it)| last(scope, it.text.clone(), it.below_stored)));
        }
        for (scope, below_stored) in gone {
            if self.offline_drafts.kept(Some(owner), &scope).is_none() {
                all.push(last(&scope, String::new(), below_stored));
            }
        }
        all
    }

    /// The server has ended the session: the worker writes the last of its drafts into its
    /// store ([`MatrixCmd::KeepDrafts`]), so that whatever brings them back from there, on a
    /// new device or once the page is loaded anew, does not bring back what was before. With them
    /// goes how much else is lost (`app::ended`).
    pub(in crate::app) fn tell_last_drafts(&mut self, drafts: Vec<LastDraft>) {
        // (If it still had to answer for an earlier end, that is not heard any more: those drafts
        // stay here.)
        self.offline_drafts.given = None;
        if let (Some(matrix), Some(owner)) = (&self.matrix, &self.user_id)
            && (!drafts.is_empty() || !self.ended.of(owner).is_empty())
        {
            let given = drafts.iter().map(|draft| {
                let scope = (draft.room_id.clone(), draft.thread.clone());
                (scope, draft.text.clone())
            });
            self.offline_drafts.given = Some((owner.clone(), given.collect()));
            matrix.send(MatrixCmd::KeepDrafts {
                user_id: owner.clone(),
                drafts,
                unsent: self.ended.of(owner),
            });
        }
    }

    /// What became of that ([`MatrixEvent::DraftsKept`]): these drafts are the store's alone
    /// from now on. All others stay here, for the next session's.
    ///
    /// [`MatrixEvent::DraftsKept`]: crate::matrix::MatrixEvent::DraftsKept
    pub(in crate::app) fn on_drafts_kept(&mut self, user_id: &str, places: Vec<Scope>) {
        if self.logged_out {
            // What the session was given there before its end is settled with this.
            self.offline_drafts.no_answer_to(&places);
        }
        let there = self.offline_drafts.let_go(user_id, places);
        // (Until the worker has looked anew the number stays as it is.)
        if self.whose_login_ended() == Some(user_id) {
            for (scope, is_one) in there {
                self.queued.draft_is_kept(scope, is_one);
            }
        }
    }
}
