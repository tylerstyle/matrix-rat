//! Parts of the room that no look reached, because so much came at once. Every answer names
//! one, until the agent has read it page by page.

use serde_json::Value;

use super::Server;
use super::ledger::{Bounded, Ledger};
use crate::agent::client::ClientError;
use crate::agent::proto::{self, Msg, Page};
use crate::locks::lock_or_recover;

/// How many gaps are. What finds no room among them is not dropped: see [`Ledger::open`]
/// and [`Server::give_up`].
pub(super) const GAPS_MAX: usize = 32;

/// A part of the room that the agent has not had and that no wait will hand over: so
/// much came between two looks that the later one did not reach back to the earlier
/// one, or what is owed from further back could not be read again. Every answer names one
/// until the agent has read it.
pub(super) struct Gap {
    /// The event that it ends before, to read on from.
    pub(super) before: String,
    /// The first message after it. (The same, unless so much stands there that is no
    /// message that a page ended in the middle of it.)
    pub(super) first: String,
    /// The message at its far end: the last that was known when it opened, or the oldest
    /// that is owed. It goes on no further, also when that is not remembered as known.
    pub(super) far: Option<String>,
    /// It is more than one gap, and what is known lies between them: only `far` ends it.
    pub(super) joined: bool,
    /// What is owed and stands in it, oldest first: that is all of it. Empty: nobody
    /// knows what does, and it goes back to what is known.
    pub(super) owed: Vec<String>,
}

impl Gap {
    /// Whether it does not go on behind `id`, which was shown to the agent.
    fn ends_at(&self, id: &str, known: &Bounded<()>) -> bool {
        self.far.as_deref() == Some(id)
            || (!self.joined && known.has(id) && !self.owed.iter().any(|owed| owed == id))
    }

    /// Where in `messages`, which have no holes, it ends, if they do not reach over it.
    pub(super) fn open_in(&self, messages: &[Msg], known: &Bounded<()>) -> Option<usize> {
        let end = messages.iter().position(|m| m.event_id == self.first)?;
        let before = messages[..end].iter();
        let over = before
            .map(|m| &m.event_id)
            .any(|id| self.ends_at(id, known));
        (!over).then_some(end)
    }
}

impl Server {
    /// What is `behind` and still owed is a gap from now on, for the agent to read: the
    /// wait that should have handed it over is at its end. What finds no room among the gaps
    /// stays owed, and the next wait tries again.
    pub(super) fn give_up(&self, behind: Vec<(String, String)>) {
        let mut ledger = lock_or_recover(&self.ledger);
        let Ledger { gaps, owed, .. } = &mut *ledger;
        for (id, next) in behind {
            if !owed.has(&id) {
                continue;
            }
            let room = gaps.len() < GAPS_MAX;
            match gaps.back_mut() {
                // (It stands directly behind another that is given up.)
                Some(gap) if !gap.owed.is_empty() && gap.before == id => {
                    gap.before.clone_from(&next);
                    gap.first = next;
                    gap.owed.push(id.clone());
                }
                _ if room => {
                    gaps.push_back(Gap {
                        before: next.clone(),
                        first: next,
                        far: Some(id.clone()),
                        joined: false,
                        owed: vec![id.clone()],
                    });
                }
                _ => continue,
            }
            owed.take(&id);
        }
    }

    /// The agent was shown `page`, the messages before `before`. A gap that this leads
    /// into ends where the page begins from now on, and is closed when the page reaches
    /// its other end, or the room's start. Returns where one is still open.
    pub(super) fn read_back(&self, before: &str, page: &Page) -> Option<String> {
        let mut ledger = lock_or_recover(&self.ledger);
        let Ledger { known, gaps, .. } = &mut *ledger;
        let messages = &page.messages[..];
        let mut open = None;
        gaps.retain_mut(|gap| {
            let near = if gap.before == before || gap.first == before {
                Some(messages.len())
            } else {
                messages.iter().position(|m| m.event_id == gap.first)
            };
            // What it shows of the gap.
            let Some(shown) = near.and_then(|near| messages.get(..near)) else {
                return true;
            };
            if page.start || shown.iter().any(|m| gap.ends_at(&m.event_id, known)) {
                return false;
            }
            if let Some(oldest) = shown.first() {
                gap.before.clone_from(&oldest.event_id);
                gap.first.clone_from(&oldest.event_id);
            } else if let Some(next) = &page.next {
                gap.before.clone_from(next);
            }
            open = Some(gap.before.clone());
            true
        });
        open
    }

    /// The messages before `before` were asked for and `err` came. If the server has no such
    /// event (any more), nobody can read on from there: a gap that ends before it is not
    /// named again, so that others are. Whether there was one.
    pub(super) fn lose_gap(&self, before: &str, err: &ClientError) -> bool {
        let gone = matches!(
            err,
            ClientError::Refused(refusal) if refusal.message == proto::NO_SUCH_MESSAGE
        );
        if !gone {
            return false;
        }
        let mut ledger = lock_or_recover(&self.ledger);
        let open = ledger.gaps.len();
        ledger.gaps.retain(|gap| gap.before != before);
        ledger.gaps.len() < open
    }

    /// Says in the answer of a tool that a part of the room was not looked at, if there
    /// is one: what the agent has not been shown and would not be told of otherwise.
    /// `open`: where the page that is answered with left one open; else the newest is
    /// named. `blank`: the room could not be loaded.
    pub(super) fn tell_gap(&self, answer: &mut Value, open: Option<String>, blank: bool) {
        let before = open.or_else(|| {
            let ledger = lock_or_recover(&self.ledger);
            ledger.gaps.back().map(|gap| gap.before.clone())
        });
        if blank || before.is_some() {
            answer["gap"] = true.into();
        }
        if let Some(before) = before {
            answer["gap_before_event_id"] = before.into();
        }
    }
}

#[cfg(test)]
mod tests;
