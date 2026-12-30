//! Events that a timeline of the SDK holds twice: each is shown once. A safety net below the SDK's own
//! fixes, which says in the log when it caught something.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher, RandomState};

use crate::model::{ItemRef, Message, MsgKind};

/// Pass-through hasher for digests already computed with [`RandomState`].
#[derive(Default)]
struct Prehashed(u64);

impl Hasher for Prehashed {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.wrapping_mul(0x1000_0000_01b3) ^ u64::from(byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// Whether a timeline of the SDK still holds events twice. The SDK has fixed every cause
/// we knew of; what takes repeated events out ([`EventDedup`], `collect::without_repeats`,
/// `agent::events_once`) is a net below it, and this is how the log says whether the net
/// still catches anything: one line for a timeline, with the number of copies alone.
#[derive(Default)]
pub(in crate::matrix) struct Repeats {
    said: bool,
}

impl Repeats {
    /// `net` took `copies` repeated events out of its timeline.
    pub(in crate::matrix) fn taken_out(&mut self, net: &'static str, copies: usize) {
        if copies > 0 && !self.said {
            self.said = true;
            tracing::debug!(net, copies, "the SDK's timeline held events twice");
        }
    }
}

/// Reusable scratch table for [`EventDedup::dedup`].
///
/// Kept per open timeline task so updates with no repeated events do a single linear
/// scan with zero heap allocations after warm-up.
#[derive(Default)]
pub(in crate::matrix) struct EventDedup {
    seen: HashSet<u64, BuildHasherDefault<Prehashed>>,
    hasher: RandomState,
    repeats: Repeats,
}

impl EventDedup {
    /// Removes duplicate event IDs from `messages` in place: each event is kept once,
    /// at its first copy's position (preserving that copy's stable `Message.id`), with
    /// the last copy's content (edits, reactions, redactions, decryptions, receipts).
    ///
    /// A safety net, for one pass over the messages. The causes known are fixed in the
    /// SDK we use: a live sync batch replayed on top of `event_cache.events()` while
    /// `TimelineBuilder::build()` runs, which left a block of events in the timeline twice
    /// while later updates targeted the trailing copy (in 0.20.0, matrix-rust-sdk PR #7284,
    /// and #7468 for updates sent out of order), and a timeline that fell behind its
    /// updates (`RecvError::Lagged`) and applied them twice (in 0.21.0, PR #7570).
    /// [`Repeats`] says in the log when there was something to take out.
    pub(in crate::matrix) fn dedup(&mut self, messages: &mut Vec<Message>) {
        if messages.len() < 2 {
            return;
        }
        self.seen.clear();
        self.seen.reserve(messages.len());
        let mut repeated = false;
        for message in messages.iter() {
            if let Some(id) = event_id(message)
                && !self.seen.insert(self.hasher.hash_one(id))
            {
                repeated = true;
                break;
            }
        }
        if !repeated {
            return;
        }
        let before = messages.len();
        dedup_with_latest(messages);
        self.repeats
            .taken_out("room", before.saturating_sub(messages.len()));
    }
}

fn event_id(message: &Message) -> Option<&str> {
    match message.item.as_ref()? {
        ItemRef::Event(id) => Some(id.as_str()),
        ItemRef::Transaction(_) => None,
    }
}

/// Exact deduplication pass run only when [`EventDedup::dedup`] spots a repeat (or a
/// hash collision). Keeps the first slot and its `Message.id`, takes the last copy's
/// content, leaves non-event items untouched, and keeps any `ReadMarker` right after
/// its preceding event's surviving copy.
fn dedup_with_latest(messages: &mut Vec<Message>) {
    let n = messages.len();
    let (dest, rm_relocate) = {
        let mut first: HashMap<&str, usize> = HashMap::with_capacity(n);
        let mut dest: Vec<usize> = Vec::with_capacity(n);
        let mut any_dup = false;
        let mut rm_pos = None;
        for (i, message) in messages.iter().enumerate() {
            if rm_pos.is_none() && message.kind == MsgKind::ReadMarker {
                rm_pos = Some(i);
            }
            if let Some(id) = event_id(message) {
                match first.entry(id) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(i);
                        dest.push(i);
                    }
                    std::collections::hash_map::Entry::Occupied(slot) => {
                        dest.push(*slot.get());
                        any_dup = true;
                    }
                }
            } else {
                dest.push(i);
            }
        }
        if !any_dup {
            // Spurious hash collision in the fast-path check; leave the list untouched.
            return;
        }
        // `ReadMarker` sits immediately after the last read event. If the SDK placed it
        // after a trailing duplicate (its `update_read_marker` searches from the back),
        // move it right after that event's surviving first copy.
        let rm_relocate = rm_pos.and_then(|rm| {
            let prev_event = messages[..rm]
                .iter()
                .rposition(|message| event_id(message).is_some())?;
            let anchor = dest[prev_event];
            (anchor < prev_event).then_some((rm, anchor))
        });
        (dest, rm_relocate)
    };

    // Move each later copy's content into its first copy's slot while keeping the first
    // copy's `id` so UI anchors (selection, scroll, edit/reply, playback) do not jump.
    for (i, &target) in dest.iter().enumerate() {
        if target < i {
            let (head, tail) = messages.split_at_mut(i);
            let first = &mut head[target];
            let later = &mut tail[0];
            // The SDK decrypts whichever copy it finds by position (keys imported from a
            // file, say), often the first: see `takes_over`.
            if !takes_over(
                first.kind == MsgKind::Undecryptable,
                later.kind == MsgKind::Undecryptable,
                true,
            ) {
                continue;
            }
            std::mem::swap(first, later);
            std::mem::swap(&mut first.id, &mut later.id);
        }
    }

    // Compact out superseded slots and track where the `ReadMarker` and its anchor land.
    let mut new_rm = None;
    let mut new_anchor = None;
    let mut write = 0;
    for (read, &target) in dest.iter().enumerate() {
        if target == read {
            if let Some((rm_pos, anchor)) = rm_relocate {
                if read == rm_pos {
                    new_rm = Some(write);
                }
                if read == anchor {
                    new_anchor = Some(write);
                }
            }
            if write != read {
                messages.swap(write, read);
            }
            write += 1;
        }
    }
    messages.truncate(write);

    if let (Some(rm_at), Some(anchor_at)) = (new_rm, new_anchor) {
        let insert_at = anchor_at + 1;
        if insert_at < rm_at {
            messages[insert_at..=rm_at].rotate_right(1);
        }
    }
}

/// Of two copies of one event that the SDK's timeline holds (see [`EventDedup`]),
/// whether `other` is the one to show in place of `shown`; `otherwise` says which it
/// would be were both locked or both readable. Decryption goes one way only, so a copy
/// still locked never stands in for one that was decrypted, and one decrypted always
/// does for one still locked.
pub(in crate::matrix) fn takes_over(
    shown_locked: bool,
    other_locked: bool,
    otherwise: bool,
) -> bool {
    if shown_locked == other_locked {
        otherwise
    } else {
        shown_locked
    }
}

#[cfg(test)]
mod tests;
