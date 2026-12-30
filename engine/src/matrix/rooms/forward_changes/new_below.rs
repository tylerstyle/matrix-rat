//! How many messages of others came in below while the app shows an older place of a room (the
//! view around a message, see [`crate::matrix::DetachedTimeline`]). The app says so at the way
//! back down: "2 new messages".
//!
//! The changes of the room's live timeline are followed for that. What stands behind the last
//! message that was known before is new, however it came to stand there. So it makes no
//! difference whether messages are added one by one, or whether the SDK drops the list and builds
//! it anew, which it does when the server left some out in between (after an outage, or when a
//! sync has to begin again): there, too, the end of the list is what came in.
//!
//! What stands before a known message is older and never counts, nor does a page of older messages,
//! or one that reached the server late and was put in between. Messages the server left out are not
//! counted either, as nobody knows how many there are.
//!
//! The kind of a change says nothing about that: with nothing in the list but a message of our own
//! that is on its way out, the SDK puts a new message in front of it, as it does with an older one.

use std::collections::{HashMap, HashSet};

use matrix_sdk::ruma::{OwnedEventId, OwnedUserId};
use matrix_sdk_ui::eyeball_im::{Vector, VectorDiff};
use matrix_sdk_ui::timeline::{EventItemOrigin, MsgLikeKind, TimelineItem, TimelineItemContent};

use crate::matrix::safety::IgnoredSet;

/// What the counting needs of one entry of the timeline.
#[derive(Clone)]
pub(super) struct Entry {
    /// None for what is no event (the line of a day), and for a message that is on its way out.
    id: Option<OwnedEventId>,
    /// Who wrote it, if it is a message of somebody else that is not deleted.
    from: Option<OwnedUserId>,
    /// It came with a page of older messages.
    older: bool,
}

impl Entry {
    pub(super) fn of(item: &TimelineItem) -> Self {
        let event = item.as_event();
        let message = event.filter(|event| {
            !event.is_own()
                && matches!(event.content(), TimelineItemContent::MsgLike(content)
                    if !matches!(content.kind, MsgLikeKind::Redacted))
        });
        Self {
            id: event.and_then(|event| Some(event.event_id()?.to_owned())),
            from: message.map(|event| event.sender().to_owned()),
            older: matches!(
                event.and_then(|event| event.origin()),
                Some(EventItemOrigin::Pagination)
            ),
        }
    }
}

/// Follows the end of a room's live timeline.
pub(super) struct NewBelow {
    entries: Vector<Entry>,
    /// What was there at the start or came in since.
    known: HashSet<OwnedEventId>,
    /// What counts, and who wrote it.
    counted: HashMap<OwnedEventId, OwnedUserId>,
}

impl NewBelow {
    pub(super) fn new(entries: Vector<Entry>) -> Self {
        let known = entries.iter().filter_map(|entry| entry.id.clone());
        Self {
            known: known.collect(),
            entries,
            counted: HashMap::new(),
        }
    }

    /// Takes changes in that came together, and tells the count if it is another one now.
    pub(super) fn apply(
        &mut self,
        changes: impl IntoIterator<Item = VectorDiff<Entry>>,
        ignored: &IgnoredSet,
    ) -> Option<u32> {
        let before = self.counted.len();
        for change in changes {
            change.apply(&mut self.entries);
        }
        let is_known = |entry: &Entry| {
            entry.older || (entry.id.as_ref()).is_some_and(|id| self.known.contains(id))
        };
        let new_from = (self.entries.iter().rposition(is_known)).map_or(0, |last| last + 1);
        for (place, entry) in self.entries.iter().enumerate() {
            let Some(id) = &entry.id else { continue };
            let Some(from) = &entry.from else {
                // Deleted since, if it counted.
                self.counted.remove(id);
                self.known.insert(id.clone());
                continue;
            };
            if self.known.contains(id) {
                continue;
            }
            self.known.insert(id.clone());
            if place >= new_from && !ignored.contains(from) {
                self.counted.insert(id.clone(), from.clone());
            }
        }
        self.told_since(before)
    }

    /// Somebody is ignored since: their messages count no more.
    pub(super) fn ignored_changed(&mut self, ignored: &IgnoredSet) -> Option<u32> {
        let before = self.counted.len();
        self.counted.retain(|_, from| !ignored.contains(from));
        self.told_since(before)
    }

    fn told_since(&self, before: usize) -> Option<u32> {
        let now = self.counted.len();
        (now != before).then(|| u32::try_from(now).unwrap_or(u32::MAX))
    }
}

#[cfg(test)]
mod tests;
