//! What becomes of the events that the pages bring. [`Walker`] takes each event once and files it
//! by what it is (`role.rs`): a message that may be an entry, an edit, a deletion. From these it
//! makes the entries of a page, each as its message is now: with its newest edit, and none for what
//! was deleted.
//!
//! An event that could not be decrypted waits here until the end of the walk. Then it is tried once
//! more, and may still change what was listed.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use matrix_sdk::deserialized_responses::TimelineEvent;
use matrix_sdk::ruma::events::AnySyncTimelineEvent;
use matrix_sdk::ruma::room_version_rules::RoomVersionRules;
use matrix_sdk::ruma::serde::Raw;
use matrix_sdk::ruma::{OwnedEventId, OwnedUserId};

use super::Source;
use super::memory::{KEPT_DELETED, KEPT_EDITED, KeptEdit, Learned, WALK_EDITED, WalkMemory};
use super::role::{Role, role};
use crate::gallery::Item;
use crate::matrix::collect::archive::{self, YIELD_CHECK_STRIDE, Yielder};
use crate::time::Zone;

/// What a page (or the late decryption) brought: messages to list, by their event,
/// newest first, and events of messages that are no entries.
#[derive(Default)]
pub(super) struct Sorted {
    messages: Vec<OwnedEventId>,
    listed: HashSet<OwnedEventId>,
    gone: Vec<String>,
}

impl Sorted {
    fn is_empty(&self) -> bool {
        self.messages.is_empty() && self.gone.is_empty()
    }

    fn list(&mut self, id: OwnedEventId) {
        if self.listed.insert(id.clone()) {
            self.messages.push(id);
        }
    }

    /// `id` is no entry: listed on this page, it is not any more.
    fn unlist(&mut self, id: &OwnedEventId) {
        if self.listed.remove(id) {
            self.messages.retain(|listed| listed != id);
        }
        self.gone.push(id.to_string());
    }
}

/// What a walk knows so far.
pub(super) struct Walker {
    rules: RoomVersionRules,
    /// Events of this walk that count towards its bound, as an archive counts them.
    pub(super) counted: usize,
    /// Every event this walk was handed, also one handed twice.
    pub(super) raw: usize,
    /// What this walk and the walks before it learned.
    learned: Learned,
    /// The events of the page looked at last.
    pub(super) last_page: Vec<OwnedEventId>,
    /// The messages this walk listed, kept for an edit that is decrypted late.
    messages: HashMap<OwnedEventId, TimelineEvent>,
    /// Not decrypted while paging, with their places: tried once more at the end.
    locked: Vec<(u64, TimelineEvent)>,
    /// The events of `locked`.
    locked_ids: HashSet<OwnedEventId>,
}

impl Walker {
    /// A walk that goes on with what `memory` says, on a copy of its own.
    pub(super) fn new(rules: RoomVersionRules, memory: Option<WalkMemory>) -> Self {
        let learned: Learned = memory
            .map(|memory| Arc::unwrap_or_clone(memory.0))
            .unwrap_or_default();
        Self {
            rules,
            counted: 0,
            raw: 0,
            // Until a page comes, the page looked at last is the last walk's: a walk
            // whose first page cannot be loaded hands it on as it was.
            last_page: learned.seen.iter().cloned().collect(),
            learned,
            messages: HashMap::new(),
            locked: Vec::new(),
            locked_ids: HashSet::new(),
        }
    }

    /// Takes an event of a page, once however often pages bring it. True if it was
    /// not seen before.
    pub(super) fn take(&mut self, event: TimelineEvent, sorted: &mut Sorted) -> bool {
        self.raw += 1;
        let id = event.event_id().map(ToOwned::to_owned);
        if let Some(id) = &id {
            self.last_page.push(id.clone());
            if !self.learned.seen.insert(id.clone()) {
                return false;
            }
        }
        if archive::is_counted_event(&event, &self.rules) {
            self.counted += 1;
        }
        let place = self.learned.next_place;
        self.learned.next_place += 1;
        self.sort(place, id, event, sorted);
        true
    }

    /// Files `event`, the one at `place`, by what it is to the gallery.
    fn sort(
        &mut self,
        place: u64,
        id: Option<OwnedEventId>,
        event: TimelineEvent,
        sorted: &mut Sorted,
    ) {
        match role(&event, &self.rules) {
            Role::Locked => {
                self.locked_ids.extend(id);
                self.locked.push((place, event));
            }
            Role::Deletion { of } => self.delete(of, sorted),
            Role::Deleted { id } => {
                self.learned.deleted.remove(&id);
                // It may be an edit whose message is not reached yet, and that may
                // still hold it: whether its deletion came first, comes later (a
                // server's pages in another order) or is not reached at all.
                self.learned.keep_redacted(id.clone());
                self.drop_deleted(&id, sorted);
            }
            Role::Edit { id, of } => {
                if self.learned.deleted.remove(&id) {
                    // Known as deleted until its message is passed: the message may
                    // hold it among its relations.
                    self.learned.deleted_edits.insert(id, of);
                    return;
                }
                if self.learned.deleted.contains(&of) {
                    return;
                }
                let event = Arc::new(event);
                self.learned
                    .keep_edit(of.clone(), KeptEdit { place, id, event });
                // Only a late decryption brings an edit after its message.
                if self.messages.contains_key(&of) {
                    sorted.list(of);
                }
            }
            Role::Message { id, media } => {
                if self.learned.deleted.remove(&id) {
                    self.forget(&id);
                    sorted.unlist(&id);
                } else if media || self.learned.edits.contains_key(&id) {
                    self.messages.insert(id.clone(), event);
                    sorted.list(id);
                }
            }
            Role::Other => {
                // Passed: a deletion of it is of no use any more.
                if let Some(id) = id {
                    self.learned.deleted.remove(&id);
                }
            }
        }
    }

    /// The deletion of event `of`: an entry of it goes at once, also one the app
    /// holds; a message of it found later is left out.
    fn delete(&mut self, of: OwnedEventId, sorted: &mut Sorted) {
        let message = self.drop_deleted(&of, sorted);
        if self.learned.deleted_count() >= KEPT_DELETED {
            return;
        }
        match message {
            Some(message) => {
                self.learned.deleted_edits.insert(of, message);
            }
            // Passed already (a deletion that comes after its event): it is not
            // reached again, unless it is tried once more at the end, not decrypted
            // yet.
            None if self.learned.seen.contains(&of) && !self.locked_ids.contains(&of) => {}
            None => {
                self.learned.deleted.insert(of);
            }
        }
    }

    /// Event `id` was deleted. An entry of it goes, also one the app holds; an edit
    /// of it no longer changes its message, which is listed again if it was. Returns
    /// that message for an edit.
    fn drop_deleted(&mut self, id: &OwnedEventId, sorted: &mut Sorted) -> Option<OwnedEventId> {
        let Some(message) = self.learned.edit_of.remove(id) else {
            self.forget(id);
            sorted.unlist(id);
            return None;
        };
        if let Some(edits) = self.learned.edits.get_mut(&message) {
            edits.retain(|edit| edit.id != *id);
            if edits.is_empty() {
                self.learned.edits.remove(&message);
            }
        }
        if self.messages.contains_key(&message) {
            sorted.list(message.clone());
        }
        Some(message)
    }

    /// Message `id` is no entry any more: what was kept for it goes.
    fn forget(&mut self, id: &OwnedEventId) {
        self.messages.remove(id);
        self.learned.drop_edits(id);
    }

    /// After a page: what is of no more use goes. A message listed by now needs to
    /// be kept only while an edit of it may still be decrypted, and the edits of a
    /// message passed only for one that is kept or still locked.
    pub(super) fn tidy(&mut self) {
        if self.locked.is_empty() {
            // An edit is newer than its message, so came before it: none of a message
            // listed by now can be decrypted late.
            self.messages.clear();
        }
        let passed: Vec<OwnedEventId> = self
            .learned
            .edits
            .keys()
            .filter(|of| {
                self.learned.seen.contains(*of)
                    && !self.messages.contains_key(*of)
                    && !self.locked_ids.contains(*of)
            })
            .cloned()
            .collect();
        for of in &passed {
            self.learned.drop_edits(of);
        }
        // Those of a message passed are left now only while it is listed or not
        // decrypted yet: they are needed when what is locked is tried again.
        let (messages, locked_ids) = (&self.messages, &self.locked_ids);
        self.learned.cap_edited(WALK_EDITED, |of| {
            messages.contains_key(of) || locked_ids.contains(of)
        });
        let Learned {
            seen,
            deleted_edits,
            ..
        } = &mut self.learned;
        deleted_edits.retain(|_, of| {
            !seen.contains(of) || messages.contains_key(of) || locked_ids.contains(of)
        });
    }

    /// The entries that the messages `sorted` lists make, newest first, and the
    /// events of those that make none.
    pub(super) async fn entries(
        &self,
        source: &mut impl Source,
        sorted: Sorted,
        zone: &Zone,
        yielder: &mut Yielder,
    ) -> (Vec<Item>, Vec<String>) {
        let Sorted {
            messages, mut gone, ..
        } = sorted;
        if messages.is_empty() {
            return (Vec::new(), gone);
        }
        // Oldest first, each message followed by its edits in the order they were
        // made, which is by their place in the room, not by when they were decrypted.
        let mut raw = Vec::new();
        for id in messages.iter().rev() {
            let Some(message) = self.messages.get(id) else {
                continue;
            };
            if let Some(deletion) = self.deleted_bundled_edit(message) {
                raw.push(deletion);
            }
            raw.push(message.clone());
            if let Some(edits) = self.learned.edits.get(id) {
                let mut edits: Vec<&KeptEdit> = edits.iter().collect();
                edits.sort_unstable_by_key(|edit| std::cmp::Reverse(edit.place));
                raw.extend(edits.into_iter().map(|edit| (*edit.event).clone()));
            }
        }
        let made = source.messages(raw, yielder).await;
        let mut found: Vec<Item> = made
            .iter()
            .rev()
            .filter_map(|message| Item::of(message, zone))
            .collect();
        found.dedup_by(|a, b| a.id == b.id);
        let listed: HashSet<&str> = found.iter().map(|item| item.id.as_str()).collect();
        for id in &messages {
            if !listed.contains(id.as_str()) {
                gone.push(id.to_string());
            }
        }
        (found, gone)
    }

    /// For a message that holds among its relations an edit that was deleted (a
    /// server may leave it there): that edit's deletion, for the messages to be made
    /// without it.
    fn deleted_bundled_edit(&self, message: &TimelineEvent) -> Option<TimelineEvent> {
        #[derive(serde::Deserialize)]
        struct Unsigned {
            #[serde(rename = "m.relations")]
            relations: Option<Relations>,
        }
        #[derive(serde::Deserialize)]
        struct Relations {
            #[serde(rename = "m.replace")]
            replace: Option<Replace>,
        }
        #[derive(serde::Deserialize)]
        struct Replace {
            event_id: OwnedEventId,
        }
        let unsigned: Unsigned = message.kind.raw().get_field("unsigned").ok()??;
        let edit = unsigned.relations?.replace?.event_id;
        if !self.learned.edit_deleted(&edit) {
            return None;
        }
        let sender = message
            .kind
            .raw()
            .get_field::<OwnedUserId>("sender")
            .ok()??;
        let deletion = serde_json::json!({
            "type": "m.room.redaction",
            // An event of its own, as an event's ID is written.
            "event_id": format!("$deleted.{}", edit.as_str().trim_start_matches('$')),
            "sender": sender,
            "origin_server_ts": 0,
            "redacts": edit,
            "content": { "redacts": edit },
        });
        let raw: Raw<AnySyncTimelineEvent> = serde_json::from_value(deletion).ok()?;
        Some(TimelineEvent::from_plaintext(raw))
    }

    /// Tries the events that could not be decrypted while paging once more, one
    /// attempt per key, and tells what those that could be now bring. Returns those
    /// that still cannot be.
    pub(super) async fn retry_locked(
        &mut self,
        source: &mut impl Source,
        zone: &Zone,
        yielder: &mut Yielder,
        tell: &mut impl FnMut(Vec<Item>, Vec<String>, usize),
    ) -> HashSet<OwnedEventId> {
        let locked = std::mem::take(&mut self.locked);
        if locked.is_empty() {
            return HashSet::new();
        }
        // Oldest first, as the retry wants them: its first try of a key is with the
        // newest event of it.
        let (places, mut events): (Vec<u64>, Vec<TimelineEvent>) = locked.into_iter().rev().unzip();
        source.retry(&mut events, yielder).await;
        let mut sorted = Sorted::default();
        let mut still = HashSet::new();
        for (at, (place, event)) in places.into_iter().zip(events).rev().enumerate() {
            if at > 0 && at.is_multiple_of(YIELD_CHECK_STRIDE) {
                yielder.maybe_yield().await;
            }
            let id = event.event_id().map(ToOwned::to_owned);
            if event.kind.is_utd() {
                still.extend(id);
            } else {
                self.sort(place, id, event, &mut sorted);
            }
        }
        // Not before: a deletion decrypted here still counts for an event of them
        // decrypted after it.
        self.locked_ids.clear();
        if !sorted.is_empty() {
            let (found, gone) = self.entries(source, sorted, zone, yielder).await;
            tell(found, gone, self.counted);
        }
        still
    }

    /// What the next walk needs: the last page's events (but those still locked: the
    /// next walk may see them decrypted), the edits of messages not passed by now (the
    /// next walk looks at older events only), of up to [`KEPT_EDITED`] messages, and
    /// the deletions of events not passed.
    pub(super) fn memory(self, still_locked: &HashSet<OwnedEventId>) -> WalkMemory {
        let mut learned = self.learned;
        let passed: Vec<OwnedEventId> = learned
            .edits
            .keys()
            .filter(|of| learned.seen.contains(*of))
            .cloned()
            .collect();
        for of in &passed {
            learned.drop_edits(of);
        }
        learned.cap_edited(KEPT_EDITED, |_| false);
        let Learned {
            seen,
            deleted_edits,
            ..
        } = &mut learned;
        deleted_edits.retain(|_, of| !seen.contains(of));
        learned.seen = self
            .last_page
            .into_iter()
            .filter(|id| !still_locked.contains(id))
            .collect();
        WalkMemory(Arc::new(learned))
    }
}

#[cfg(test)]
mod tests;
