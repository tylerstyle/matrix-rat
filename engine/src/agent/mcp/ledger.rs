//! What the server remembers of the room's messages, within bounds: which are known, which the
//! agent is owed, which it was handed and what they said then.

use std::collections::{HashMap, VecDeque};

use super::gaps::{GAPS_MAX, Gap};
use crate::agent::proto::Msg;

/// Up to where the agent has seen the room.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Anchor {
    /// Everything up to and including this event. (A room that showed no message
    /// has no such point: a read that failed looks the same, and taking it for an
    /// empty room would make all the room holds news later.)
    After(String),
}

/// The newest so many ids with what is kept of each; the oldest make way.
pub(super) struct Bounded<V> {
    pub(super) kept: HashMap<String, V>,
    pub(super) order: VecDeque<String>,
    most: usize,
}

impl<V> Bounded<V> {
    fn new(most: usize) -> Self {
        Self {
            kept: HashMap::new(),
            order: VecDeque::new(),
            most,
        }
    }

    pub(super) fn put(&mut self, id: &str, value: V) {
        if self.kept.insert(id.to_owned(), value).is_none() {
            self.order.push_back(id.to_owned());
            while self.order.len() > self.most {
                if let Some(oldest) = self.order.pop_front() {
                    self.kept.remove(&oldest);
                }
            }
        }
    }

    pub(super) fn has(&self, id: &str) -> bool {
        self.kept.contains_key(id)
    }

    pub(super) fn take(&mut self, id: &str) {
        if self.kept.remove(id).is_some() {
            self.order.retain(|kept| kept != id);
        }
    }
}

/// What the server remembers of the room's messages, to tell what is news to the
/// agent. Where a message stands in the room is not enough for that: older messages
/// are loaded later, an answer missed in a gap of the sync turns up between messages
/// seen long ago, and a message handed over can change afterwards.
pub(super) struct Ledger {
    /// Every message a look at the room has shown. A look takes the room's newest
    /// [`proto::READ_MAX`](crate::agent::proto::READ_MAX), and reads further back when none of them
    /// is known, so what is known has no holes but [`Self::gaps`]: a message that is not known but
    /// stands after one that is was not there at the time. (What a wait only hears is not
    /// known by that: something can be missing before it. The next look finds out.)
    pub(super) known: Bounded<()>,
    /// Where looks did not reach back to what was known, oldest first; at most
    /// [`GAPS_MAX`].
    pub(super) gaps: VecDeque<Gap>,
    /// Messages the agent is still owed, wherever they stand: those that turned up
    /// among what was seen (missed in a gap of the sync, loaded later), and those
    /// that named the configured user as their sender without counting as the
    /// user's (not verified, not readable yet). Each stays until it is handed over.
    pub(super) owed: Bounded<Owed>,
    /// What was handed to the agent, with a mark of what each said then: one that
    /// says something else now (edited, deleted, readable at last) is news again.
    pub(super) handed: Bounded<u64>,
    /// What a wait left out of a long backlog, and said so: it counts as seen. (Not one
    /// that was told from where to look: what that leaves out stays owed.)
    pub(super) left_out: Bounded<()>,
    /// The last message of the last look: up to there the room is known, but for the gaps.
    pub(super) last: Option<String>,
}

impl Ledger {
    pub(super) fn new() -> Self {
        Self {
            known: Bounded::new(KNOWN_MAX),
            gaps: VecDeque::new(),
            owed: Bounded::new(OPEN_MAX),
            handed: Bounded::new(OPEN_MAX),
            left_out: Bounded::new(OPEN_MAX),
            last: None,
        }
    }

    /// There is a gap before `before`, where a look ended that began with the message `first`
    /// and reached nothing that is known. If there are too many, it becomes one with the
    /// last of them, which is older, as all that is known.
    pub(super) fn open(&mut self, before: String, first: String) {
        if self.gaps.len() >= GAPS_MAX
            && let Some(last) = self.gaps.back_mut()
        {
            last.before = before;
            last.first = first;
            last.joined = true;
            last.owed.clear();
            return;
        }
        // (No look has shown anything: then it is the agent's own question that is known.)
        let far = self.last.as_ref().or(self.known.order.back()).cloned();
        self.gaps.push_back(Gap {
            before,
            first,
            far,
            joined: false,
            owed: Vec::new(),
        });
    }

    /// Where in `messages`, which has no holes, the part begins that a look may take for
    /// seen. Usually that is all. But if a gap ends in the middle of them and they do not
    /// reach over it, what stands before its end is a piece of the gap: that is for the
    /// agent to read.
    pub(super) fn sound_from(&self, messages: &[Msg]) -> usize {
        let gaps = self.gaps.iter().filter(|gap| gap.owed.is_empty());
        gaps.filter_map(|gap| gap.open_in(messages, &self.known))
            .max()
            .unwrap_or(0)
    }

    /// Whether `message` was handed over saying something else than it does now.
    pub(super) fn changed(&self, message: &Msg) -> bool {
        self.handed
            .kept
            .get(&message.event_id)
            .is_some_and(|said| *said != said_by(message))
    }
}

/// What a message says, as one number.
pub(super) fn said_by(message: &Msg) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (
        &message.kind,
        &message.body,
        message.edited,
        message.truncated,
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// How many messages are remembered as seen, and as owed or handed over.
const KNOWN_MAX: usize = 4000;

const OPEN_MAX: usize = 1000;

/// What is remembered of a message that the agent is owed.
pub(super) struct Owed {
    /// It would end a wait as it was when a look showed it last.
    pub(super) counts: bool,
    /// The message that stood behind it then: it stands before that one, however much came
    /// since.
    pub(super) next: Option<String>,
    /// It does not count (it names the user as its sender and could not be taken as
    /// theirs), and the agent was shown it and why.
    pub(super) shown: bool,
}
