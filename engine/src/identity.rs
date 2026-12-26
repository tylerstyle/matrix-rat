//! People whose encryption identity changed: what the app knows of them for the open
//! room's banner and its list, and the requests that accept a new identity or withdraw
//! a verification.
//!
//! A person's identity is the key that vouches for all their sessions. When another
//! one takes its place (they reset it, or someone in between put theirs there),
//! messages still reach them: matrix-sdk shares the room keys with all their sessions.
//! So nothing is held back; the user is told, and decides. The worker watches the open
//! room ([`crate::matrix::IdentityCmd::Watch`]) and lists the people with such a change.
//! Accepting a new identity, or withdrawing a verification, is a decision about the
//! person, not the room: it counts in every room at once.
//!
//! The people the user had verified are listed as well when the user's own identity was
//! replaced: they are not verified any more, though nothing about them changed.

use std::fmt;
use std::time::Duration;

use crate::model::disambiguated;
use crate::text::{is_blank, sanitize_line, truncate};
use crate::time::Instant;
use crate::verify::GUARD;

/// The most people the worker lists for a room; beyond, they are only counted.
pub const LIST_MAX: usize = 50;
/// The widest a name is kept, in cells (a name told apart by its ID gets the ID on top).
pub const NAME_MAX: usize = 48;
/// The most requests that wait for their answers at once. Each is a click of the
/// user's; more would mean the worker does not answer.
const PENDING_MAX: usize = 16;
/// Enter that comes so soon after the one before is a key held down: many terminals send it
/// as presses, one after the other.
const HELD: Duration = Duration::from_millis(250);

/// What changed, which decides the way out. A verified identity that changed comes
/// first: it is the graver of the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Warning {
    /// The identity had been verified: the verification is withdrawn (and the new
    /// identity taken as theirs), or the person is verified again.
    VerifiedChanged,
    /// The identity had not been verified: the new one is accepted, or the person is
    /// verified.
    Changed,
    /// The verification does not count any more, and nothing is known of a change of theirs:
    /// most likely the user's own identity was replaced. The person is verified again.
    Lapsed,
}

/// Which key an identity is (its public main key): to tell whether it is still the one that
/// the user was told about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct IdentityKey(pub [u8; 32]);

/// Hand-written: the key says whose it is.
impl fmt::Debug for IdentityKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("IdentityKey(..)")
    }
}

/// Someone in the open room whose identity changed, or who is not verified any more.
#[derive(Clone, PartialEq, Eq)]
pub struct ChangedPerson {
    pub user_id: String,
    /// Their name in the room: one line, safe to draw and short, with their ID after
    /// it where another member goes by the same name.
    pub name: String,
    pub warning: Warning,
    /// The identity the warning is about, where it could be read.
    pub key: Option<IdentityKey>,
    /// Stands for this person with this warning about this identity, and for nothing else
    /// that is ever listed: what a click carries. Given by [`Identities::listed`].
    pub number: u64,
}

/// Hand-written: who it is stays out of logs.
impl fmt::Debug for ChangedPerson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChangedPerson({:?})", self.warning)
    }
}

impl ChangedPerson {
    /// `name`: the display name the room has for them, if any; the part of their ID
    /// before the server stands in for a blank one. `ambiguous`: another member goes
    /// by the same name.
    pub fn new(user_id: String, name: Option<&str>, ambiguous: bool, warning: Warning) -> Self {
        let clean = name
            .map(|name| sanitize_line(name).trim().to_owned())
            .filter(|name| !is_blank(name))
            .unwrap_or_else(|| crate::matrix::fallback_localpart(&user_id));
        let short = truncate(&clean, NAME_MAX);
        let name = if ambiguous {
            disambiguated(&short, &truncate(&user_id, NAME_MAX))
        } else {
            short
        };
        Self {
            user_id,
            name,
            warning,
            key: None,
            number: 0,
        }
    }

    pub fn with_key(mut self, key: Option<IdentityKey>) -> Self {
        self.key = key;
        self
    }

    /// Whether `other` says the same of the same person: what a decision was about.
    fn same(&self, other: &Self) -> bool {
        self.user_id == other.user_id && self.warning == other.warning && self.key == other.key
    }

    /// Whether the name carries the user ID already, as [`Self::new`] puts it there
    /// where another member goes by the same name. Only the person's own ID counts: a
    /// name that ends in someone else's is just a name.
    pub fn shows_id(&self) -> bool {
        let id = disambiguated("", &truncate(&self.user_id, NAME_MAX));
        self.name.len() > id.len() && self.name.ends_with(&id)
    }
}

/// What the open room's banner says: the one person, or how many there are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Banner<'a> {
    One(&'a ChangedPerson),
    Many(usize),
    /// Nobody's identity is known to have changed, but so many people are not verified any
    /// more.
    Lapsed(usize),
}

/// Hand-written: the person's name stays out of logs.
impl fmt::Debug for Banner<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::One(person) => write!(f, "One({:?})", person.warning),
            Self::Many(count) => write!(f, "Many({count})"),
            Self::Lapsed(count) => write!(f, "Lapsed({count})"),
        }
    }
}

/// What the command palette needs of the banner: an owned copy.
#[derive(Clone, PartialEq, Eq)]
pub enum Offer {
    One { name: String, warning: Warning },
    Many(usize),
    Lapsed(usize),
}

/// Hand-written: the person's name stays out of logs.
impl fmt::Debug for Offer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::One { warning, .. } => write!(f, "One({warning:?})"),
            Self::Many(count) => write!(f, "Many({count})"),
            Self::Lapsed(count) => write!(f, "Lapsed({count})"),
        }
    }
}

impl From<Banner<'_>> for Offer {
    fn from(banner: Banner<'_>) -> Self {
        match banner {
            Banner::One(person) => Self::One {
                name: person.name.clone(),
                warning: person.warning,
            },
            Banner::Many(count) => Self::Many(count),
            Banner::Lapsed(count) => Self::Lapsed(count),
        }
    }
}

/// The room the worker watches for the app, and the number its lists quote.
#[derive(Clone, PartialEq, Eq)]
pub struct Watched {
    pub id: u64,
    pub room_id: String,
}

/// A request to accept a new identity or withdraw a verification, waiting for its
/// answer.
#[derive(Clone, PartialEq, Eq)]
pub struct Pending {
    pub request: u64,
    pub user_id: String,
    /// For the note that says it was done.
    pub name: String,
    pub warning: Warning,
}

/// Hand-written: who it is for stays out of logs.
impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pending({}, {:?})", self.request, self.warning)
    }
}

/// What the app keeps: the watch of the open room, the people it found there, and the
/// requests under way.
#[derive(Default)]
pub struct Identities {
    /// `None` while no room is watched (none open, an invitation, not encrypted, no
    /// account). A list that quotes another number is for a room shown before, and
    /// dropped.
    pub watch: Option<Watched>,
    pub next_watch: u64,
    /// The people of the watched room whose identity changed, as the worker last
    /// listed them: at most [`LIST_MAX`], graver changes first.
    pub people: Vec<ChangedPerson>,
    /// How many there are, the listed ones among them.
    pub total: usize,
    pub pending: Vec<Pending>,
    /// The last number given to a person of the list; it goes on from room to room.
    last_number: u64,
    /// When the list changed last, or was opened: see [`Self::armed`].
    changed_at: Option<Instant>,
}

/// Hand-written: the people's ids and names stay out of logs; counts only.
impl fmt::Debug for Identities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identities")
            .field("watch", &self.watch.as_ref().map(|watch| watch.id))
            .field("people", &self.people.len())
            .field("total", &self.total)
            .field("pending", &self.pending)
            .finish()
    }
}

impl Identities {
    /// The banner for `room_id`, if it is the watched room and someone there has a
    /// changed identity, or is not verified any more. Those whose identity changed come
    /// first, and only they are counted while there are any.
    pub fn banner(&self, room_id: &str) -> Option<Banner<'_>> {
        if self.watch.as_ref()?.room_id != room_id {
            return None;
        }
        let first = self.people.first()?;
        let changed = match self.changed() {
            // Everybody listed is one of them: so may be those there was no room for.
            changed if changed == self.people.len() => self.total,
            changed => changed,
        };
        match (changed, self.total) {
            (_, 0) => None,
            (0, 1) | (1, _) => Some(Banner::One(first)),
            (0, total) => Some(Banner::Lapsed(total)),
            (changed, _) => Some(Banner::Many(changed)),
        }
    }

    /// How many of the listed people have another identity than before.
    pub fn changed(&self) -> usize {
        self.people
            .iter()
            .filter(|person| person.warning != Warning::Lapsed)
            .count()
    }

    /// The buttons that decide about a person count: not for a moment after the list became
    /// another one, or was opened ([`GUARD`]), so that a key or click meant for who was there
    /// before does not decide about who is there now.
    pub fn armed(&self) -> bool {
        self.changed_at.is_none_or(|at| at.elapsed() >= GUARD)
    }

    pub fn rearm(&mut self) {
        self.changed_at = Some(Instant::now());
    }

    /// The guard time is over.
    #[cfg(test)]
    pub fn settle(&mut self) {
        self.changed_at = None;
    }

    /// Where the person with this number is in the list.
    pub fn place(&self, number: u64) -> Option<usize> {
        self.people
            .iter()
            .position(|person| person.number == number)
    }

    /// Starts watching `room_id` under a new number, dropping what was found for the
    /// room before. Returns the number.
    pub fn watch(&mut self, room_id: String) -> u64 {
        self.next_watch += 1;
        self.watch = Some(Watched {
            id: self.next_watch,
            room_id,
        });
        self.people.clear();
        self.total = 0;
        self.next_watch
    }

    /// Stops watching. Returns whether something was watched.
    pub fn unwatch(&mut self) -> bool {
        self.people.clear();
        self.total = 0;
        self.watch.take().is_some()
    }

    /// Takes the worker's list for watch `id`; a list for another is dropped. Returns
    /// whether it was taken. Bounded again here: the list is what gets drawn.
    pub fn listed(&mut self, id: u64, mut people: Vec<ChangedPerson>, total: usize) -> bool {
        if self.watch.as_ref().map(|watch| watch.id) != Some(id) {
            return false;
        }
        people.truncate(LIST_MAX);
        self.total = total.max(people.len());
        let mut other = people.len() != self.people.len();
        for (index, person) in people.iter_mut().enumerate() {
            let before = self.people.iter().position(|before| before.same(person));
            other |= before != Some(index);
            person.number = match before {
                Some(before) => self.people[before].number,
                None => {
                    self.last_number += 1;
                    self.last_number
                }
            };
        }
        self.people = people;
        if other {
            self.rearm();
        }
        true
    }

    /// The person no longer needs a word: their new identity was accepted, or the
    /// verification withdrawn. The worker's next list says so too; this is at once.
    pub fn resolved(&mut self, user_id: &str) {
        let before = self.people.len();
        self.people.retain(|person| person.user_id != user_id);
        if self.people.len() < before {
            self.total = self.total.saturating_sub(1).max(self.people.len());
            self.rearm();
        }
    }

    /// Notes a request for `user_id`. `false` where one for them is under way already,
    /// or too many are.
    pub fn ask(&mut self, pending: Pending) -> bool {
        if self.pending.len() >= PENDING_MAX
            || self
                .pending
                .iter()
                .any(|asked| asked.user_id == pending.user_id)
        {
            return false;
        }
        self.pending.push(pending);
        true
    }

    /// Whether a request for `user_id` is under way.
    pub fn asked(&self, user_id: &str) -> bool {
        self.pending.iter().any(|asked| asked.user_id == user_id)
    }

    /// The request `request` was answered: what it was, if it was ours.
    pub fn answered(&mut self, request: u64) -> Option<Pending> {
        let at = self
            .pending
            .iter()
            .position(|asked| asked.request == request)?;
        Some(self.pending.remove(at))
    }

    /// The session ended: nothing is watched, nothing waits. The numbers go on, so that
    /// nothing of the old session is taken for the new one's.
    pub fn reset(&mut self) {
        let Self {
            watch,
            people,
            total,
            pending,
            next_watch: _,
            last_number: _,
            // Only when the list changed last.
            changed_at: _,
        } = self;
        *watch = None;
        people.clear();
        *total = 0;
        pending.clear();
    }
}

/// The note shown once it was done.
pub fn done_note(name: &str, warning: Warning) -> String {
    match warning {
        Warning::Changed => format!("Accepted the new identity of {name}"),
        Warning::VerifiedChanged | Warning::Lapsed => {
            format!("Withdrew the verification of {name}")
        }
    }
}

/// The controls of the list popup and of the banner. Keys and clicks both resolve to these.
/// Each names the person by [`ChangedPerson::number`], not by the row: if they are not there
/// any more, or it is another warning by now, it does nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Click {
    /// Accept the person's new identity, or withdraw their verification.
    Resolve(u64),
    /// Show that person's details.
    Details(u64),
}

/// The list of people with a changed identity in the open room. The list itself is
/// [`Identities::people`]: it changes while the popup is open.
#[derive(Debug, Clone, Default)]
pub struct IdentitiesPopup {
    pub selected: usize,
    pub scroll: usize,
    /// List rows as of the last draw; PageUp/PageDown move by it.
    pub page: usize,
    pub reveal: bool,
    /// When Enter came last.
    entered_at: Option<Instant>,
}

impl IdentitiesPopup {
    pub fn new() -> Self {
        Self {
            reveal: true,
            ..Self::default()
        }
    }

    /// Moves the selection by `delta` rows of `len`.
    pub fn step(&mut self, delta: isize, len: usize) {
        self.select(self.selected.saturating_add_signed(delta), len);
    }

    pub fn select(&mut self, index: usize, len: usize) {
        self.selected = index.min(len.saturating_sub(1));
        self.reveal = true;
    }

    /// The selected row, kept within a list that may have become shorter.
    pub fn current(&self, len: usize) -> Option<usize> {
        (len > 0).then(|| self.selected.min(len - 1))
    }

    /// Enter was pressed. Whether it is a new press, and not one held down ([`HELD`]).
    pub fn enter(&mut self) -> bool {
        let last = self.entered_at.replace(Instant::now());
        last.is_none_or(|at| at.elapsed() >= HELD)
    }

    /// Any time has passed since Enter was pressed last.
    #[cfg(test)]
    pub fn let_go(&mut self) {
        self.entered_at = None;
    }

    pub fn scroll_by(&mut self, lines: isize) {
        self.scroll = self.scroll.saturating_add_signed(lines);
        self.reveal = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOM: &str = "!room:example.org";
    const BOB: &str = "@bob:example.org";
    const CAROL: &str = "@carol:example.org";

    fn person(user_id: &str, name: &str, warning: Warning) -> ChangedPerson {
        ChangedPerson::new(user_id.into(), Some(name), false, warning)
    }

    /// As it is in the list, which gave it that number.
    fn numbered(number: u64, person: ChangedPerson) -> ChangedPerson {
        ChangedPerson { number, ..person }
    }

    /// The number is the person's for as long as it is the same warning about the same
    /// identity; and only then nothing changed that a press could be meant for.
    #[test]
    fn a_number_stands_for_the_person_the_warning_and_the_identity() {
        let key = |n: u8| Some(IdentityKey([n; 32]));
        let bob = |warning, n| person(BOB, "Bob", warning).with_key(key(n));
        let carol = || person(CAROL, "Carol", Warning::Changed).with_key(key(9));
        let mut identities = Identities::default();
        assert!(identities.armed());
        let id = identities.watch(ROOM.into());
        let now = |identities: &mut Identities, people: Vec<ChangedPerson>| {
            let total = people.len();
            assert!(identities.listed(id, people, total));
            let armed = identities.armed();
            identities.settle();
            let numbers: Vec<u64> = identities.people.iter().map(|p| p.number).collect();
            (numbers, armed)
        };
        let first = now(&mut identities, vec![bob(Warning::Changed, 1), carol()]);
        assert_eq!(first, (vec![1, 2], false));
        let same = now(&mut identities, vec![bob(Warning::Changed, 1), carol()]);
        assert_eq!(same, (vec![1, 2], true));
        // Another name is no other person.
        let renamed = person(CAROL, "Caroline", Warning::Changed).with_key(key(9));
        let named = now(&mut identities, vec![bob(Warning::Changed, 1), renamed]);
        assert_eq!(named, (vec![1, 2], true));
        assert_eq!(identities.people[1].name, "Caroline");
        let turned = now(&mut identities, vec![carol(), bob(Warning::Changed, 1)]);
        assert_eq!(turned, (vec![2, 1], false));
        let another_key = now(&mut identities, vec![carol(), bob(Warning::Changed, 2)]);
        assert_eq!(another_key, (vec![2, 3], false));
        let another_kind = now(&mut identities, vec![bob(Warning::Lapsed, 2), carol()]);
        assert_eq!(another_kind, (vec![4, 2], false));
        assert_eq!((identities.place(4), identities.place(3)), (Some(0), None));
        // Gone and back, or in another room: never one that was given before.
        identities.resolved(BOB);
        assert!(!identities.armed());
        identities.settle();
        assert_eq!(now(&mut identities, vec![carol()]), (vec![2], true));
        let back = now(&mut identities, vec![bob(Warning::Lapsed, 2), carol()]);
        assert_eq!(back, (vec![5, 2], false));
        identities.reset();
        let id = identities.watch(ROOM.into());
        assert!(identities.listed(id, vec![carol()], 1));
        assert_eq!(identities.people[0].number, 6);
        // The guard time ends by itself.
        identities.changed_at = Instant::now().checked_sub(GUARD);
        assert!(identities.armed());
    }

    #[test]
    fn a_name_is_made_safe_short_and_told_apart_and_a_blank_one_is_the_id() {
        let person = ChangedPerson::new(
            BOB.into(),
            Some("Bob\u{1b}[31m\nthe builder"),
            false,
            Warning::Changed,
        );
        assert!(!person.name.contains('\u{1b}'), "{:?}", person.name);
        assert!(!person.name.contains('\n'), "{:?}", person.name);
        assert!(person.name.starts_with("Bob"), "{:?}", person.name);
        let long = "B".repeat(500);
        let person = ChangedPerson::new(BOB.into(), Some(&long), false, Warning::Changed);
        assert_eq!(crate::text::width(&person.name), NAME_MAX);
        let person = ChangedPerson::new(BOB.into(), Some("Bob"), true, Warning::Changed);
        assert_eq!(person.name, "Bob (@bob:example.org)");
        assert!(person.shows_id());
        // A long ID is cut where it goes into the name: still seen as there.
        let long_id = format!("@{}:example.org", "b".repeat(80));
        let person = ChangedPerson::new(long_id, Some("Bob"), true, Warning::Changed);
        assert!(person.shows_id(), "{:?}", person.name);
        // Not told apart, or told apart by someone else's ID: the name alone.
        assert!(!ChangedPerson::new(BOB.into(), Some("Bob"), false, Warning::Changed).shows_id());
        let posing = ChangedPerson::new(
            BOB.into(),
            Some("Carol (@carol:example.org)"),
            false,
            Warning::Changed,
        );
        assert!(!posing.shows_id());
        let person = ChangedPerson::new(BOB.into(), Some("  "), false, Warning::Changed);
        assert_eq!(person.name, "bob");
        let person = ChangedPerson::new(BOB.into(), None, false, Warning::Changed);
        assert_eq!(person.name, "bob");
    }

    #[test]
    fn the_banner_is_for_the_watched_room_and_names_one_person_or_counts_them() {
        let mut state = Identities::default();
        assert_eq!(state.banner(ROOM), None);
        let id = state.watch(ROOM.into());
        assert_eq!(state.banner(ROOM), None);
        let bob = numbered(1, person(BOB, "Bob", Warning::Changed));
        assert!(state.listed(id, vec![bob.clone()], 1));
        assert_eq!(state.banner(ROOM), Some(Banner::One(&bob)));
        assert_eq!(state.banner("!other:example.org"), None);
        let carol = person(CAROL, "Carol", Warning::VerifiedChanged);
        assert!(state.listed(id, vec![carol, bob.clone()], 2));
        assert_eq!(state.banner(ROOM), Some(Banner::Many(2)));
        // One listed of more than were sent: counted, not named.
        assert!(state.listed(id, vec![bob], 70));
        assert_eq!(state.banner(ROOM), Some(Banner::Many(70)));
        assert!(state.listed(id, Vec::new(), 0));
        assert_eq!(state.banner(ROOM), None);
    }

    /// Whose verification lapsed with the user's own identity is not counted among those
    /// whose identity changed.
    #[test]
    fn the_banner_counts_changed_identities_before_lapsed_verifications() {
        let mut state = Identities::default();
        let id = state.watch(ROOM.into());
        let bob = numbered(3, person(BOB, "Bob", Warning::Changed));
        let carol = person(CAROL, "Carol", Warning::VerifiedChanged);
        let dave = numbered(1, person("@dave:example.org", "Dave", Warning::Lapsed));
        let erin = person("@erin:example.org", "Erin", Warning::Lapsed);
        assert!(state.listed(id, vec![dave.clone()], 1));
        assert_eq!(state.banner(ROOM), Some(Banner::One(&dave)));
        assert!(state.listed(id, vec![dave.clone(), erin.clone()], 2));
        assert_eq!(state.banner(ROOM), Some(Banner::Lapsed(2)));
        assert!(state.listed(id, vec![dave.clone()], 70));
        assert_eq!(state.banner(ROOM), Some(Banner::Lapsed(70)));
        assert!(state.listed(id, vec![bob.clone(), dave.clone(), erin.clone()], 3));
        assert_eq!(state.banner(ROOM), Some(Banner::One(&bob)));
        assert!(state.listed(id, vec![carol, bob, dave, erin], 4));
        assert_eq!(state.banner(ROOM), Some(Banner::Many(2)));
        assert_eq!(state.changed(), 2);
    }

    #[test]
    fn a_list_for_an_earlier_watch_is_dropped_and_a_new_watch_starts_empty() {
        let mut state = Identities::default();
        let first = state.watch(ROOM.into());
        assert!(state.listed(first, vec![person(BOB, "Bob", Warning::Changed)], 1));
        let second = state.watch("!other:example.org".into());
        assert_ne!(first, second);
        assert!(state.people.is_empty());
        assert!(!state.listed(first, vec![person(BOB, "Bob", Warning::Changed)], 1));
        assert!(state.people.is_empty());
        assert!(state.unwatch());
        assert!(!state.listed(second, vec![person(BOB, "Bob", Warning::Changed)], 1));
        assert!(!state.unwatch());
    }

    #[test]
    fn a_list_longer_than_the_most_is_cut_and_counted() {
        let mut state = Identities::default();
        let id = state.watch(ROOM.into());
        let people = (0..LIST_MAX + 20)
            .map(|n| person(&format!("@p{n}:example.org"), "P", Warning::Changed))
            .collect();
        assert!(state.listed(id, people, 3));
        assert_eq!(state.people.len(), LIST_MAX);
        assert_eq!(state.total, LIST_MAX);
    }

    #[test]
    fn a_resolved_person_leaves_the_list_at_once() {
        let mut state = Identities::default();
        let id = state.watch(ROOM.into());
        let bob = person(BOB, "Bob", Warning::Changed);
        let carol = numbered(1, person(CAROL, "Carol", Warning::VerifiedChanged));
        assert!(state.listed(id, vec![carol.clone(), bob], 5));
        state.resolved(BOB);
        assert_eq!(state.people, vec![carol]);
        assert_eq!(state.total, 4);
        // Someone not listed changes nothing.
        state.resolved("@dave:example.org");
        assert_eq!(state.total, 4);
    }

    #[test]
    fn one_request_per_person_waits_and_the_answer_finds_it() {
        let mut state = Identities::default();
        let ask = |request, user_id: &str| Pending {
            request,
            user_id: user_id.into(),
            name: "Name".into(),
            warning: Warning::Changed,
        };
        assert!(state.ask(ask(1, BOB)));
        assert!(!state.ask(ask(2, BOB)), "one for Bob is under way");
        assert!(state.asked(BOB));
        assert!(state.ask(ask(3, CAROL)));
        assert_eq!(state.answered(2), None);
        assert_eq!(state.answered(1).map(|p| p.user_id), Some(BOB.to_owned()));
        assert!(!state.asked(BOB));
        for n in 0..PENDING_MAX as u64 {
            state.ask(ask(10 + n, &format!("@p{n}:example.org")));
        }
        assert_eq!(state.pending.len(), PENDING_MAX);
        state.reset();
        assert!(state.pending.is_empty());
        assert!(state.watch.is_none());
    }

    #[test]
    fn debug_output_names_no_one() {
        let mut state = Identities::default();
        let id = state.watch(ROOM.into());
        let bob = person(BOB, "Bob Secret", Warning::Changed);
        let bob = bob.with_key(Some(IdentityKey([213; 32])));
        state.listed(id, vec![bob.clone()], 1);
        state.ask(Pending {
            request: 4,
            user_id: BOB.into(),
            name: "Bob Secret".into(),
            warning: Warning::Changed,
        });
        let banner = state.banner(ROOM).unwrap();
        let offer = Offer::from(banner);
        let text = format!("{state:?} {bob:?} {banner:?} {offer:?} {:?}", bob.key);
        for private in ["bob", "Bob", "Secret", "room", "example", "213"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }

    #[test]
    fn the_popup_keeps_its_selection_inside_a_shrinking_list() {
        let mut popup = IdentitiesPopup::new();
        popup.step(5, 3);
        assert_eq!(popup.selected, 2);
        assert_eq!(popup.current(1), Some(0));
        assert_eq!(popup.current(0), None);
        popup.step(-9, 3);
        assert_eq!(popup.selected, 0);
    }
}
