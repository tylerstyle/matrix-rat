//! What a walk learns on its way ([`Learned`]) and hands on to the one that goes on from there
//! ([`WalkMemory`]): the edits of messages it has not reached yet, what was deleted, and the events
//! of its last page.
//!
//! A room can hold any number of edits and deletions, and somebody may forge them: so only so many
//! of them are kept. The limits stand at the top.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::Arc;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::OwnedEventId;

/// Deletions of events not reached yet that a walk keeps, at most. Beyond them, an
/// entry the app holds still goes at once, and a server leaves no file in a message
/// it deleted, so only a server that does not delete what it was asked to would show
/// such a message.
pub(super) const KEPT_DELETED: usize = 2_000;
/// Edits of one message kept, at most: the newest. An older one counts only if all
/// newer ones are not valid (another sender's, say).
const EDITS_PER_MESSAGE: usize = 8;
/// Messages whose edits a walk keeps, at most; those that waited longest go first,
/// the most likely to be of a message long gone, or of none.
pub(super) const WALK_EDITED: usize = 256;
/// Of them, those of messages not reached yet that a walk hands on to the next one.
pub(super) const KEPT_EDITED: usize = 32;
/// Events a walk reached as the server deleted them, kept, at most: the last
/// reached. Their relation went with their content, so an edit among them is not
/// known as one, and its message, not reached yet, may still hold it.
const KEPT_REDACTED: usize = 256;

/// What a walk learned that the next one, going on where it stopped, needs: the
/// events of its last page (the next one's first page may bring them again), the
/// edits of messages it has not reached yet (an edit is newer than its message, so it
/// comes first), what was deleted, and how far it came.
///
/// It is small: a page of event IDs, at most [`KEPT_DELETED`] deletions and
/// [`KEPT_REDACTED`] events the server deleted, and the edits of at most
/// [`KEPT_EDITED`] messages, [`EDITS_PER_MESSAGE`] each, whose events are shared, not
/// copied. The app keeps it with the gallery, so it goes when the gallery goes, and
/// hands it to the walk that goes on.
/// That walk learns on a copy of its own: one stopped half-way (another collection
/// took the worker) leaves it as it was, right for going on from the same place again.
#[derive(Clone, Default)]
pub struct WalkMemory(pub(super) Arc<Learned>);

/// Hand-written: only how many.
impl fmt::Debug for WalkMemory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WalkMemory")
            .field("seen", &self.0.seen.len())
            .field("edited", &self.0.edits.len())
            .field("deleted", &(self.0.deleted_count() + self.0.redacted.len()))
            .finish()
    }
}

#[cfg(test)]
impl WalkMemory {
    /// Whether both are the same memory, not two copies.
    pub(crate) fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What a walk knows of the room so far, and what [`WalkMemory`] holds of it.
#[derive(Clone, Default)]
pub(super) struct Learned {
    /// Events looked at, for one that two pages bring: in a walk all of its events,
    /// in a memory those of the last page.
    pub(super) seen: HashSet<OwnedEventId>,
    /// Edits by the message they change.
    pub(super) edits: HashMap<OwnedEventId, Vec<KeptEdit>>,
    /// The message each edit of `edits` changes, by the edit.
    pub(super) edit_of: HashMap<OwnedEventId, OwnedEventId>,
    /// Events deleted that were not reached yet.
    pub(super) deleted: HashSet<OwnedEventId>,
    /// Edits deleted, by the edit, of the message they changed, until it is passed: a
    /// server may still hold such an edit among the message's relations.
    pub(super) deleted_edits: HashMap<OwnedEventId, OwnedEventId>,
    /// Events deleted that were reached as the server deleted them, with nothing left
    /// to tell an edit by (nor its message): the last [`KEPT_REDACTED`], for a
    /// message that still holds one of them among its relations.
    redacted: VecDeque<OwnedEventId>,
    /// The place of the next event looked at: counts up going back through the room,
    /// from one walk to the next.
    pub(super) next_place: u64,
}

/// An edit kept for the message it changes, with its place in the room.
#[derive(Clone)]
pub(super) struct KeptEdit {
    pub(super) place: u64,
    pub(super) id: OwnedEventId,
    pub(super) event: Arc<TimelineEvent>,
}

impl Learned {
    pub(super) fn deleted_count(&self) -> usize {
        self.deleted.len() + self.deleted_edits.len()
    }

    /// Keeps edit `edit` of message `of`, and of that message's edits the newest
    /// [`EDITS_PER_MESSAGE`].
    pub(super) fn keep_edit(&mut self, of: OwnedEventId, edit: KeptEdit) {
        self.edit_of.insert(edit.id.clone(), of.clone());
        let kept = self.edits.entry(of).or_default();
        kept.push(edit);
        if kept.len() > EDITS_PER_MESSAGE
            && let Some(oldest) = kept
                .iter()
                .enumerate()
                .max_by_key(|(_, edit)| edit.place)
                .map(|(at, _)| at)
        {
            let gone = kept.swap_remove(oldest);
            self.edit_of.remove(&gone.id);
        }
    }

    /// Event `id`, deleted, was reached as the server deleted it: kept among the last
    /// [`KEPT_REDACTED`] such, in case it was an edit.
    pub(super) fn keep_redacted(&mut self, id: OwnedEventId) {
        if self.redacted.contains(&id) {
            return;
        }
        if self.redacted.len() >= KEPT_REDACTED {
            self.redacted.pop_front();
        }
        self.redacted.push_back(id);
    }

    /// Whether edit `id` is known as deleted.
    pub(super) fn edit_deleted(&self, id: &OwnedEventId) -> bool {
        self.deleted_edits.contains_key(id)
            || self.deleted.contains(id)
            || self.redacted.contains(id)
    }

    /// The edits of message `of` go.
    pub(super) fn drop_edits(&mut self, of: &OwnedEventId) {
        if let Some(kept) = self.edits.remove(of) {
            for edit in kept {
                self.edit_of.remove(&edit.id);
            }
        }
    }

    /// Keeps the edits of the `most` messages whose newest edit came last, and those
    /// of the messages `needed` says are needed still (passed, but listed or not
    /// decrypted yet: an edit, or the message, may still be decrypted at the end of
    /// the walk), however many, besides the `most`.
    pub(super) fn cap_edited(&mut self, most: usize, needed: impl Fn(&OwnedEventId) -> bool) {
        if self.edits.len() <= most {
            return;
        }
        let mut waiting: Vec<(u64, OwnedEventId)> = self
            .edits
            .iter()
            .filter(|(of, _)| !needed(of))
            .map(|(of, kept)| {
                let newest = kept.iter().map(|edit| edit.place).min().unwrap_or(0);
                (newest, of.clone())
            })
            .collect();
        // The longest waiting have the lowest places: they were seen first.
        waiting.sort_unstable_by_key(|(place, _)| *place);
        // Those needed do not count towards `most`: however many there are, the edits
        // of `most` messages not reached yet are kept besides theirs.
        let over = waiting.len().saturating_sub(most);
        for (_, of) in waiting.into_iter().take(over) {
            self.drop_edits(&of);
        }
    }
}

#[cfg(test)]
mod tests;
