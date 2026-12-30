//! Where the app itself knows of a draft, or knows that there is none any more. The question
//! before a logout counts these, and asks the worker only for all the others (`app::queued`).

use std::collections::HashSet;

use super::{App, OfflineDrafts, Scope};

impl OfflineDrafts {
    /// What is kept of the drafts of `owner`, as [`App::drafts_here`] says it.
    pub(super) fn there(&self, owner: &str) -> impl Iterator<Item = (Scope, bool)> {
        let kept = self.by_owner.get(owner).into_iter();
        let kept = kept.flat_map(|kept| kept.resend_only.iter().chain(&kept.dirty));
        kept.filter_map(|(scope, draft)| {
            let is_one = !draft.text.trim().is_empty();
            (is_one || !draft.below_stored).then(|| (scope.clone(), is_one))
        })
    }
}

impl App {
    /// What the app knows of drafts by itself: for each conversation where it has one, or has
    /// seen what the store had, whether there is one now. Elsewhere the store knows better.
    /// `ended`: the account whose session ended, at the login screen.
    pub(crate) fn drafts_here(&self, ended: Option<&str>) -> Vec<(Scope, bool)> {
        if let Some(owner) = ended {
            return self.offline_drafts.there(owner).collect();
        }
        let open = self.draft_scope();
        let rooms = self.rooms.iter().filter(|room| !room.draft.is_empty());
        let mut scopes: HashSet<Scope> = rooms.map(|room| (room.id.clone(), None)).collect();
        let threads = self.threads.drafts.keys().cloned();
        scopes.extend(threads.map(|(room, root)| (room, Some(root))));
        scopes.extend(self.drafts.aside.keys().cloned());
        scopes.extend(self.attach.stashes().cloned());
        scopes.extend(self.drafts.told.iter().cloned());
        scopes.extend(self.drafts.handed.values().map(|sent| sent.scope.clone()));
        if let Some((room, Some(_))) = &open {
            scopes.insert((room.clone(), None));
        }
        scopes.extend(open.clone());
        let here = scopes.into_iter().filter_map(|scope| {
            let text = match open.as_ref() == Some(&scope) {
                true => self.draft_text(&scope),
                false => self.waiting_draft(&scope)?,
            };
            let is_one = !text.trim().is_empty();
            // Without one here, the store may have one that is still on its way. But of a text that
            // is with the worker the store has it from here, until the send queue does
            // (`Drafts::to_store`): that is a message, which nobody is to count twice.
            let knows =
                self.drafts.told.contains(&scope) || self.drafts.held_text(&scope).is_some();
            (is_one || knows).then_some((scope, is_one))
        });
        let refused = self.refused_drafts().into_iter();
        let refused = refused.map(|(scope, text)| (scope, !text.trim().is_empty()));
        here.chain(refused).collect()
    }
}

#[cfg(test)]
mod tests;
