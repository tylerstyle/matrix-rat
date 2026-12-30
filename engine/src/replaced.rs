//! Replaced rooms. A room that was upgraded (or closed) has a tombstone, which names the
//! room it continues in, its successor; the new room's creation names the room it
//! continues, its predecessor. The worker reads both from the room's state
//! ([`Lineage::read`]); the app shows a banner over the old room ([`banner`]), leaves
//! the old room out of the room list once the new one is joined ([`superseded`]), and
//! links the new room back to the old one.
//!
//! Every id here comes from someone else's state event: each is checked, may not be the
//! room's own, and a chain of rooms is followed only so far and never round in a circle.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;

use crate::manage::{checked_room_id, server_of_room, server_of_user};
use crate::text::{is_blank, sanitize_line, truncate};

/// The most of a tombstone's own words that are kept, in columns: someone else's text,
/// shown on one line.
pub const REASON_MAX: usize = 160;
/// The most rooms followed from one room to the room it continues in, and on, or back the same
/// way. So many older versions of a room the room list leaves out, and as many are left together
/// with it (`matrix::manage::leaving`): nobody leaves a room along with another one that the list
/// shows beside it. A longer chain than this is made up.
pub const CHAIN_MAX: usize = 64;

/// How a room is linked to the room that replaced it and to the room it replaced.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Lineage {
    /// The room has a tombstone: it was closed, and nothing more is said in it.
    pub tombstoned: bool,
    /// The room it continues in, if the tombstone names a valid one.
    pub successor: Option<String>,
    /// The tombstone's own words, on one line and bounded; none if blank.
    pub reason: Option<String>,
    /// The room this one continues, if its creation names a valid one.
    pub predecessor: Option<String>,
    /// Servers that know the old room: that of whoever made this one (they were in the
    /// old room to upgrade it), and the old room id's own, where it has one.
    pub predecessor_via: Vec<String>,
}

/// Hand-written: which rooms, and what the tombstone says, stay out of logs.
impl fmt::Debug for Lineage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lineage")
            .field("tombstoned", &self.tombstoned)
            .field("successor", &self.successor.is_some())
            .field("reason", &self.reason.is_some())
            .field("predecessor", &self.predecessor.is_some())
            .field("predecessor_via", &self.predecessor_via.len())
            .finish()
    }
}

/// A room's tombstone as its state has it: the room it names, and its words.
#[derive(Clone, Copy, Default)]
pub struct TombstoneText<'a> {
    pub replacement: Option<&'a str>,
    pub body: Option<&'a str>,
}

impl Lineage {
    /// From the room's state. `own`: the room's id; `tombstone`: its tombstone, if it
    /// has one; `predecessor` and `creator`: from its creation (the room it continues,
    /// and who made it).
    pub fn read(
        own: &str,
        tombstone: Option<TombstoneText<'_>>,
        predecessor: Option<&str>,
        creator: Option<&str>,
    ) -> Self {
        // A room that points at itself points nowhere.
        let other = |id: &str| checked_room_id(id).filter(|id| id != own);
        let (tombstoned, successor, reason) = match tombstone {
            Some(text) => (
                true,
                text.replacement.and_then(other),
                text.body
                    .map(|body| truncate(sanitize_line(body.trim()).trim(), REASON_MAX))
                    .filter(|body| !is_blank(body)),
            ),
            None => (false, None, None),
        };
        let predecessor = predecessor.and_then(other);
        let mut predecessor_via = Vec::new();
        if let Some(old) = &predecessor {
            for server in [creator.and_then(server_of_user), server_of_room(old)]
                .into_iter()
                .flatten()
            {
                if !predecessor_via.contains(&server) {
                    predecessor_via.push(server);
                }
            }
        }
        Self {
            tombstoned,
            successor,
            reason,
            predecessor,
            predecessor_via,
        }
    }
}

/// The rooms the room list leaves out: each that continues in a room we are in,
/// directly or through others that were replaced in turn; the list keeps the newest.
/// `rooms`: each room's id, its lineage, and whether we are in it (an invitation or a
/// request to join is not enough). A step counts only if the new room names the old
/// one back (its creation does, after an upgrade): a tombstone alone, pointing at any
/// room we happen to be in, hides nothing. A chain that comes back on itself, or goes
/// on too long, leaves out none of its rooms: better two rooms listed than none.
pub fn superseded<'a>(
    rooms: impl IntoIterator<Item = (&'a str, &'a Lineage, bool)>,
) -> HashSet<String> {
    let rooms: HashMap<&str, (&Lineage, bool)> = rooms
        .into_iter()
        .map(|(id, lineage, joined)| (id, (lineage, joined)))
        .collect();
    let mut out = HashSet::new();
    for (&id, &(lineage, joined)) in &rooms {
        if !joined || lineage.successor.is_none() {
            continue;
        }
        // Along the chain as far as rooms we are in go; where it ends is the newest.
        let mut seen = HashSet::from([id]);
        let mut at = id;
        let mut ends = true;
        while let Some(next) = rooms.get(at).and_then(|(l, _)| l.successor.as_deref()) {
            let follows = rooms.get(next).is_some_and(|&(next_lineage, joined)| {
                joined && next_lineage.predecessor.as_deref() == Some(at)
            });
            if !follows {
                break;
            }
            if seen.len() > CHAIN_MAX || !seen.insert(next) {
                ends = false;
                break;
            }
            at = next;
        }
        if ends && at != id {
            out.insert(id.to_owned());
        }
    }
    out
}

/// What a room that the user is in says of the room it replaced, and of the one it continues in.
pub struct Links<Id> {
    pub replaced: Option<Id>,
    pub goes_on_in: Option<Id>,
}

/// The older versions of the room `newest` that are left with it, the newest first: the user is in
/// each of them, and each and the room after it name one another. `links`: what a room says, none
/// of a room that the user is not in. The one that leaves the rooms and the one that says what is
/// lost with them both ask this, so that they mean the same rooms.
pub fn older_versions<Id: Clone + Eq + Hash>(
    newest: &Id,
    links: impl Fn(&Id) -> Option<Links<Id>>,
) -> Vec<Id> {
    back_from(newest, |newer| {
        let older = links(newer)?.replaced?;
        let goes_on_in = links(&older)?.goes_on_in?;
        (goes_on_in == *newer).then_some(older)
    })
}

/// Goes back from the room `newest` to the one `before` it, and so on, for what is left with it: to
/// each room once, and not to more than [`CHAIN_MAX`]: those are the ones that the room list leaves
/// out.
pub fn back_from<Id: Clone + Eq + Hash>(
    newest: &Id,
    before: impl Fn(&Id) -> Option<Id>,
) -> Vec<Id> {
    let mut seen = HashSet::from([newest.clone()]);
    let mut older: Vec<Id> = Vec::new();
    while older.len() < CHAIN_MAX {
        let at = older.last().unwrap_or(newest);
        match before(at) {
            Some(next) if seen.insert(next.clone()) => older.push(next),
            Some(_) | None => break,
        }
    }
    older
}

/// What the banner over a closed room says, and whether it offers to go to the room it
/// continues in. `successor_name`: that room's name, where the room list has it.
pub fn banner(lineage: &Lineage, successor_name: Option<&str>) -> Option<(String, bool)> {
    if !lineage.tombstoned {
        return None;
    }
    Some(match (&lineage.successor, successor_name) {
        (Some(_), Some(name)) if !is_blank(name) => {
            (format!(" This room continues in {name}"), true)
        }
        (Some(_), _) => (" This room continues in a new room".to_owned(), true),
        (None, _) => match &lineage.reason {
            Some(reason) => (format!(" This room was closed: {reason}"), false),
            None => (" This room was closed".to_owned(), false),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "!old:example.org";
    const NEW: &str = "!new:example.org";

    fn tombstone<'a>(replacement: Option<&'a str>, body: Option<&'a str>) -> TombstoneText<'a> {
        TombstoneText { replacement, body }
    }

    fn continuing_in(successor: &str) -> Lineage {
        Lineage {
            tombstoned: true,
            successor: Some(successor.to_owned()),
            ..Lineage::default()
        }
    }

    /// The lineages of rooms `ids` upgraded one after the other: each continues in the
    /// next, and names the one before.
    fn chain(ids: &[&str]) -> Vec<Lineage> {
        (0..ids.len())
            .map(|n| Lineage {
                tombstoned: n + 1 < ids.len(),
                successor: ids.get(n + 1).map(|id| (*id).to_owned()),
                predecessor: n.checked_sub(1).map(|before| ids[before].to_owned()),
                ..Lineage::default()
            })
            .collect()
    }

    #[test]
    fn a_tombstone_names_the_room_it_continues_in_and_says_why() {
        let lineage = Lineage::read(
            OLD,
            Some(tombstone(
                Some(NEW),
                Some("  This room has been replaced\n "),
            )),
            None,
            None,
        );
        assert!(lineage.tombstoned);
        assert_eq!(lineage.successor.as_deref(), Some(NEW));
        assert_eq!(
            lineage.reason.as_deref(),
            Some("This room has been replaced")
        );
        assert_eq!(lineage.predecessor, None);
        // A room without one is just a room.
        assert_eq!(Lineage::read(OLD, None, None, None), Lineage::default());
    }

    #[test]
    fn a_tombstone_pointing_at_its_own_room_or_at_no_room_names_none() {
        for bad in [
            OLD,
            "#alias:example.org",
            "not a room",
            "!new:exa mple.org",
            "!new\u{202e}:example.org",
            "",
        ] {
            let lineage = Lineage::read(OLD, Some(tombstone(Some(bad), None)), None, None);
            assert!(lineage.tombstoned, "{bad:?}");
            assert_eq!(lineage.successor, None, "{bad:?}");
        }
        let long = format!("!{}:example.org", "a".repeat(300));
        let lineage = Lineage::read(OLD, Some(tombstone(Some(&long), None)), None, None);
        assert_eq!(lineage.successor, None);
        // Newer rooms have ids without a server part: still rooms.
        let lineage = Lineage::read(
            OLD,
            Some(tombstone(Some("!abcdefghijklmnop"), None)),
            None,
            None,
        );
        assert_eq!(lineage.successor.as_deref(), Some("!abcdefghijklmnop"));
    }

    #[test]
    fn the_reason_of_a_tombstone_is_cleaned_and_bounded() {
        let long = "word ".repeat(200);
        let lineage = Lineage::read(
            OLD,
            Some(tombstone(
                Some(NEW),
                Some(&format!("\u{1b}[31mred\u{7}\n{long}")),
            )),
            None,
            None,
        );
        let reason = lineage.reason.unwrap();
        assert!(!reason.contains('\u{1b}') && !reason.contains('\u{7}'));
        assert!(!reason.contains('\n'));
        assert!(crate::text::width(&reason) <= REASON_MAX);
        // Blank words are no reason.
        let lineage = Lineage::read(
            OLD,
            Some(tombstone(Some(NEW), Some(" \u{200b} "))),
            None,
            None,
        );
        assert_eq!(lineage.reason, None);
    }

    #[test]
    fn a_new_room_names_the_old_one_and_where_to_find_it() {
        let lineage = Lineage::read(NEW, None, Some(OLD), Some("@alice:matrix.example"));
        assert!(!lineage.tombstoned);
        assert_eq!(lineage.predecessor.as_deref(), Some(OLD));
        assert_eq!(
            lineage.predecessor_via,
            ["matrix.example".to_owned(), "example.org".to_owned()]
        );
        // The same server once; a room id without one adds none.
        let lineage = Lineage::read(NEW, None, Some(OLD), Some("@alice:example.org"));
        assert_eq!(lineage.predecessor_via, ["example.org".to_owned()]);
        let lineage = Lineage::read(NEW, None, Some("!opaque"), Some("bad user"));
        assert_eq!(lineage.predecessor.as_deref(), Some("!opaque"));
        assert!(lineage.predecessor_via.is_empty());
        // Not itself.
        let lineage = Lineage::read(NEW, None, Some(NEW), Some("@alice:example.org"));
        assert_eq!(lineage.predecessor, None);
        assert!(lineage.predecessor_via.is_empty());
    }

    #[test]
    fn an_old_room_leaves_the_list_once_the_new_one_is_joined() {
        let lineages = chain(&[OLD, NEW]);
        let (old, new) = (&lineages[0], &lineages[1]);
        // Not joined yet (or only invited): the old room stays.
        assert!(superseded([(OLD, old, true)]).is_empty());
        assert!(superseded([(OLD, old, true), (NEW, new, false)]).is_empty());
        // Joined: it goes.
        assert_eq!(
            superseded([(OLD, old, true), (NEW, new, true)]),
            HashSet::from([OLD.to_owned()])
        );
    }

    #[test]
    fn a_tombstone_pointing_at_a_room_that_does_not_name_it_back_hides_nothing() {
        // Any room we are in, named by a tombstone: it was not made from this one.
        let old = continuing_in(NEW);
        assert!(superseded([(OLD, &old, true), (NEW, &Lineage::default(), true)]).is_empty());
        // Nor is a room made from another one.
        let other = Lineage {
            predecessor: Some("!other:example.org".into()),
            ..Lineage::default()
        };
        assert!(superseded([(OLD, &old, true), (NEW, &other, true)]).is_empty());
    }

    #[test]
    fn a_chain_of_replaced_rooms_keeps_only_the_newest() {
        let (a, b, c) = ("!a:example.org", "!b:example.org", "!c:example.org");
        let lineages = chain(&[a, b, c]);
        let (to_b, to_c, last) = (&lineages[0], &lineages[1], &lineages[2]);
        assert_eq!(
            superseded([(a, to_b, true), (b, to_c, true), (c, last, true)]),
            HashSet::from([a.to_owned(), b.to_owned()])
        );
        // The middle room was never joined: the first stays, the chain stops there.
        assert_eq!(
            superseded([(a, to_b, true), (b, to_c, false), (c, last, true)]),
            HashSet::new()
        );
    }

    #[test]
    fn rooms_that_continue_in_each_other_all_stay() {
        let (a, b) = ("!a:example.org", "!b:example.org");
        // Each made from the other, each continuing in the other.
        let to_b = Lineage {
            predecessor: Some(b.to_owned()),
            ..continuing_in(b)
        };
        let to_a = Lineage {
            predecessor: Some(a.to_owned()),
            ..continuing_in(a)
        };
        assert!(superseded([(a, &to_b, true), (b, &to_a, true)]).is_empty());
        // A room that is its own successor (were it ever let through) stays too.
        let to_self = Lineage {
            predecessor: Some(a.to_owned()),
            ..continuing_in(a)
        };
        assert!(superseded([(a, &to_self, true)]).is_empty());
    }

    #[test]
    fn a_chain_too_long_to_be_true_hides_nothing() {
        let ids: Vec<String> = (0..=CHAIN_MAX + 1)
            .map(|n| format!("!r{n}:example.org"))
            .collect();
        let lineages = chain(&ids.iter().map(String::as_str).collect::<Vec<_>>());
        let hidden = superseded(
            ids.iter()
                .zip(&lineages)
                .map(|(id, lineage)| (id.as_str(), lineage, true)),
        );
        // The first rooms' chains are too long; the last ones' are short enough.
        assert!(!hidden.contains(&ids[0]));
        assert!(hidden.contains(&ids[ids.len() - 2]));
        assert!(!hidden.contains(&ids[ids.len() - 1]));
    }

    #[test]
    fn the_banner_says_where_the_room_continues() {
        assert_eq!(banner(&Lineage::default(), None), None);
        let lineage = continuing_in(NEW);
        assert_eq!(
            banner(&lineage, Some("Rust")),
            Some((" This room continues in Rust".to_owned(), true))
        );
        assert_eq!(
            banner(&lineage, None),
            Some((" This room continues in a new room".to_owned(), true))
        );
        assert_eq!(
            banner(&lineage, Some("\u{200b}")),
            Some((" This room continues in a new room".to_owned(), true))
        );
        // Closed for good: no room to go to, the words of whoever closed it.
        let closed = Lineage {
            tombstoned: true,
            reason: Some("Moved to the forum".into()),
            ..Lineage::default()
        };
        assert_eq!(
            banner(&closed, None),
            Some((
                " This room was closed: Moved to the forum".to_owned(),
                false
            ))
        );
        let closed = Lineage {
            tombstoned: true,
            ..Lineage::default()
        };
        assert_eq!(
            banner(&closed, None),
            Some((" This room was closed".to_owned(), false))
        );
    }

    #[test]
    fn the_debug_output_of_a_lineage_names_no_room() {
        let lineage = Lineage::read(
            OLD,
            Some(tombstone(Some(NEW), Some("secret reason"))),
            Some("!older:example.org"),
            Some("@alice:example.org"),
        );
        let shown = format!("{lineage:?}");
        assert!(!shown.contains("example.org"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
        assert!(!shown.contains("alice"), "{shown}");
    }
}
