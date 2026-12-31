//! What the two notes hold together: the uploads that a start has found and the app has not told of
//! yet, and those that were under way as the last session ended.

use super::{MAX_NOTED, MAX_UNNOTED, Noted};

/// A note as it is read ([`super::decode`]): the uploads that it names, and how many more there were.
pub(super) type Read = (Vec<Noted>, usize);

/// All of them, each once.
///
/// A start puts those under way among the untold ones, and only then takes their own note away
/// ([`super::take_interrupted`]). Where it ended in between, all of `under_way` is in `untold` as
/// well, and what [`MAX_NOTED`] left no room for is there as a number. That can be told where both
/// name the same upload. It has to be supposed where `untold` was full before, and so names none of
/// them. In both cases `untold` counts at least as many more as it has no names for: if not, they are
/// others.
///
/// This much stays open: an interrupted start that found nothing but a number is not known by
/// anything, so that number counts twice. And where `untold` is full and counts enough more for
/// another reason, those under way do not count.
pub(super) fn together(untold: Read, under_way: Read) -> Read {
    let (mut all, more) = untold;
    let (cut, cut_more) = under_way;
    let (found, names) = (all.len(), cut.len());
    for noted in cut {
        if !all.contains(&noted) {
            all.push(noted);
        }
    }
    let others = all.len() - found;
    let is_full = found >= MAX_NOTED;
    let without_name = cut_more.saturating_add(if is_full { others } else { 0 });
    let are_in_it = (others < names || is_full) && more >= without_name.min(MAX_UNNOTED);
    if !are_in_it {
        return (all, more.saturating_add(cut_more));
    }
    if is_full {
        all.truncate(found);
    }
    (all, more)
}
