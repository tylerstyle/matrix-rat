//! The folder of the drafts file did not answer in time as somebody logged in (`at_login.rs`), and the
//! session goes on without the file. It is read again at the next login of the same run; and as the app
//! closes, if this run has given the store anything since: at the next start the file's text would
//! take the place of that. It is late for one account only: each has a file of its own.
//!
//! By then the user has seen stored drafts, and may have sent, deleted or changed them. So a text of
//! the file that they were told already does not come back, nor does the file delete one that they
//! have seen there. Any other goes above what they have written, as at any start.

use std::collections::HashMap;

use super::file::PendingDraft;
use super::offline::OfflineDrafts;
use crate::app::attach::Scope;
use crate::matrix::holds;

/// What happened while an account's drafts file could not be read.
#[derive(Default)]
pub(super) struct Meanwhile {
    /// What the store told first of each conversation.
    told: HashMap<Scope, String>,
    /// It was given drafts.
    has_stored: bool,
}

impl OfflineDrafts {
    /// The file of `owner` did not answer in time. Nothing is written in its place until it does.
    /// (That of another account lies beside it, and is changed all the same.)
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn file_is_late_for(&mut self, owner: &str) {
        self.late_files.entry(owner.to_owned()).or_default();
    }

    /// It did, or there is none.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn file_is_not_late_for(&mut self, owner: &str) {
        self.late_files.remove(owner);
    }

    pub(super) fn is_file_late_for(&self, owner: &str) -> bool {
        self.late_files.contains_key(owner)
    }

    /// The store of `owner` has told its draft of `scope`.
    pub(super) fn told_without_file(&mut self, owner: Option<&str>, scope: &Scope, text: &str) {
        if let Some(meanwhile) = owner.and_then(|owner| self.late_files.get_mut(owner)) {
            let told = meanwhile.told.entry(scope.clone());
            told.or_insert_with(|| text.to_owned());
        }
    }

    #[cfg(test)]
    pub(super) fn told_meanwhile(&self, owner: &str, scope: &Scope) -> Option<&String> {
        self.late_files.get(owner)?.told.get(scope)
    }

    /// The store of `owner` is given a draft.
    pub(super) fn stores_without_file(&mut self, owner: Option<&str>) {
        if let Some(meanwhile) = owner.and_then(|owner| self.late_files.get_mut(owner)) {
            meanwhile.has_stored = true;
        }
    }

    /// The account whose file is still to be read, if a quit must not leave that to the next
    /// start.
    #[cfg(not(target_family = "wasm"))]
    pub(super) fn due_at_quit(&self) -> Option<&String> {
        let due = self.file_due.as_ref();
        let due = due.filter(|owner| !self.is_file_late_for(owner));
        let late = self.late_files.iter().filter(|(_, it)| it.has_stored);
        due.or_else(|| late.map(|(owner, _)| owner).min())
    }

    /// The file of `owner` is read at last, and has `drafts`: those stay that the user does not
    /// know. True if the file is not right any more as it is.
    pub(super) fn without_what_was_told(
        &mut self,
        owner: &str,
        drafts: &mut Vec<PendingDraft>,
    ) -> bool {
        let Some(Meanwhile { told, .. }) = self.late_files.remove(owner) else {
            return false;
        };
        drafts.retain(|draft| {
            let scope = (draft.room_id.clone(), draft.thread.clone());
            let told = told.get(&scope);
            told.is_none_or(|told| !draft.text.trim().is_empty() && !holds(told, &draft.text))
        });
        !told.is_empty()
    }
}
