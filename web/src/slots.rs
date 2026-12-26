//! What the avatars ([`crate::avatars`]) and the pictures ([`crate::pictures`]) laid over
//! the grid have in common: which of the page's elements stay from one frame to the next,
//! and which pictures of a frame are really there.

use std::collections::HashSet;
use std::hash::Hash;

/// What has to change on the page for a frame. `S` is a slot of the frame: its key, with
/// where it goes.
#[derive(Debug, PartialEq, Eq)]
pub struct SlotDiff<K, S> {
    pub remove: Vec<K>,
    pub create: Vec<S>,
    pub update: Vec<S>,
}

/// The least that has to change from the slots that are there (`active`) to those of the
/// frame (`next`, each with the key that `key` reads).
pub fn diff<K: Copy + Eq + Hash, S>(
    active: &HashSet<K>,
    next: Vec<S>,
    key: impl Fn(&S) -> K,
) -> SlotDiff<K, S> {
    let keep: HashSet<K> = next.iter().map(&key).collect();
    let (update, create) = next
        .into_iter()
        .partition(|slot| active.contains(&key(slot)));
    SlotDiff {
        remove: active.difference(&keep).copied().collect(),
        create,
        update,
    }
}

/// The placements whose element could be made: one that failed must not count as placed,
/// or the next frame would not try it again.
pub fn placed_without_failed<P: Copy>(
    placements: &[P],
    failed_ids: &[u64],
    id: impl Fn(&P) -> u64,
) -> Vec<P> {
    placements
        .iter()
        .copied()
        .filter(|placement| !failed_ids.contains(&id(placement)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_that_stay_are_moved_and_only_the_others_are_made_or_removed() {
        let active = HashSet::from([1, 2, 3]);
        let mut changes = diff(&active, vec![(2, "b"), (4, "d"), (3, "c")], |slot| slot.0);
        changes.remove.sort_unstable();
        assert_eq!(
            changes,
            SlotDiff {
                remove: vec![1],
                // In the order of the frame.
                create: vec![(4, "d")],
                update: vec![(2, "b"), (3, "c")],
            }
        );
    }

    #[test]
    fn what_failed_does_not_count_as_placed() {
        let placements = [(1, 'a'), (2, 'b'), (1, 'c')];
        assert_eq!(
            placed_without_failed(&placements, &[], |placement| placement.0),
            placements
        );
        assert_eq!(
            placed_without_failed(&placements, &[1, 7], |placement| placement.0),
            [(2, 'b')]
        );
    }
}
