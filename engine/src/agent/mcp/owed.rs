//! What the agent is owed: messages that it has not had, or that say something else now. They
//! come with the next answer; what is not taken as the user's word is told as a count.

use serde_json::Value;

use super::Server;
use super::ledger::{Owed, said_by};
use super::look::holds;
use crate::agent::proto::Msg;
use crate::locks::lock_or_recover;

impl Server {
    /// What would end a wait, is owed to the agent and is not among `read`, the room's
    /// newest messages, oldest first: its id, and that of the message behind it.
    pub(super) fn owed_behind(&self, read: &[Msg]) -> Vec<(String, String)> {
        // (The room could not be loaded: then nothing is before that.)
        let Some(oldest) = read.first() else {
            return Vec::new();
        };
        let ledger = lock_or_recover(&self.ledger);
        let ids = ledger.owed.order.iter().filter(|id| !holds(read, id));
        ids.filter_map(|id| {
            let owed = ledger.owed.kept.get(id).filter(|owed| owed.counts)?;
            let next = owed.next.as_ref().unwrap_or(&oldest.event_id);
            Some((id.clone(), next.clone()))
        })
        .collect()
    }

    /// How many messages would end a wait that the agent has not been shown.
    pub(super) fn still_owed(&self) -> usize {
        let ledger = lock_or_recover(&self.ledger);
        ledger.owed.kept.values().filter(|owed| owed.counts).count()
    }

    /// The messages that name the user as their sender, could not be taken as theirs, and
    /// were not shown to the agent.
    pub(super) fn doubted_unshown(&self) -> Vec<String> {
        let ledger = lock_or_recover(&self.ledger);
        let owed = ledger.owed.kept.iter();
        owed.filter(|(_, owed)| !owed.counts && !owed.shown)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether the message `id`, which does not count as the user's, was shown to the agent.
    pub(super) fn has_been_shown(&self, id: &str) -> bool {
        let ledger = lock_or_recover(&self.ledger);
        ledger.owed.kept.get(id).is_some_and(|owed| owed.shown)
    }

    /// Says in the answer of a tool how many messages name the user as their sender without
    /// counting as theirs, if there are any: a count, no text, so that nobody wonders why an
    /// answer is not taken.
    pub(super) fn tell_doubted(answer: &mut Value, doubted: usize) {
        if doubted > 0 {
            answer["untrusted_from_user"] = doubted.into();
        }
    }

    /// Whether `message`, wherever it stands, is news: handed over saying something
    /// else, or owed and the user's word (or, with no user set up, anyone's) now.
    pub(super) fn reopened(&self, message: &Msg) -> bool {
        let ledger = lock_or_recover(&self.ledger);
        ledger.changed(message)
            || (ledger.owed.has(&message.event_id) && self.weigh(message).is_ok())
    }

    /// Whether the agent has `message` saying what it says now, or was told that it was
    /// left out.
    pub(super) fn has_as_it_is(&self, message: &Msg) -> bool {
        let ledger = lock_or_recover(&self.ledger);
        ledger.left_out.has(&message.event_id)
            || (ledger.handed.has(&message.event_id) && !ledger.changed(message))
    }

    /// The agent is owed this message, which stands before `next`: it is news until it is
    /// handed over.
    pub(super) fn owe(&self, message: &Msg, next: Option<&Msg>) {
        let counts = self.weigh(message).is_ok();
        let mut ledger = lock_or_recover(&self.ledger);
        if ledger.handed.has(&message.event_id) || ledger.left_out.has(&message.event_id) {
            return;
        }
        let known = ledger.owed.kept.get_mut(&message.event_id);
        let shown = known.as_ref().is_some_and(|owed| owed.shown);
        let next = next
            .map(|next| next.event_id.clone())
            .or_else(|| known.and_then(|owed| owed.next.take()));
        let owed = Owed {
            counts,
            next,
            shown,
        };
        ledger.owed.put(&message.event_id, owed);
    }

    /// `message`, which stands before `next`, would end a wait and is not handed over now: it
    /// was not looked up yet, or a wait with a point of its own had too many. Unless the agent
    /// has it as it is, it is owed, also if a wait left it out before.
    pub(super) fn put_off(&self, message: &Msg, next: Option<String>) {
        let mut ledger = lock_or_recover(&self.ledger);
        if ledger.handed.has(&message.event_id) && !ledger.changed(message) {
            return;
        }
        ledger.left_out.take(&message.event_id);
        let known = ledger.owed.kept.get_mut(&message.event_id);
        let owed = Owed {
            counts: true,
            next: next.or_else(|| known.and_then(|owed| owed.next.take())),
            shown: false,
        };
        ledger.owed.put(&message.event_id, owed);
    }

    /// `message` says something now that is no news to anyone: nothing of it is owed.
    pub(super) fn settle(&self, message: &Msg) {
        lock_or_recover(&self.ledger).owed.take(&message.event_id);
    }

    /// The messages `ids` are not owed any more: a wait left them out of a long
    /// backlog, and they count as seen.
    pub(super) fn release<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let mut ledger = lock_or_recover(&self.ledger);
        for id in ids {
            ledger.owed.take(id);
            ledger.left_out.put(id, ());
        }
    }

    /// `message` names the user as its sender and does not count as theirs. One the
    /// agent has (it was the user's when handed over: deleted since, or no longer
    /// trusted) is not told again for what it says now; any other is owed. `shown`: the
    /// agent is shown it now.
    pub(super) fn doubt(&self, message: &Msg, shown: bool) {
        let mut ledger = lock_or_recover(&self.ledger);
        match ledger.handed.kept.get_mut(&message.event_id) {
            Some(said) => *said = said_by(message),
            None => {
                let known = ledger.owed.kept.get_mut(&message.event_id);
                let before = known.as_ref().is_some_and(|owed| owed.shown);
                let owed = Owed {
                    counts: false,
                    next: known.and_then(|owed| owed.next.take()),
                    shown: shown || before,
                };
                ledger.owed.put(&message.event_id, owed);
            }
        }
    }

    /// `messages` are shown to the agent as they are now. One that names the user
    /// as its sender without counting as theirs is not taken as handed over.
    pub(super) fn hand(&self, messages: &[Msg]) {
        for message in messages {
            if matches!(self.weigh(message), Err(Some(_))) {
                self.doubt(message, true);
                continue;
            }
            let mut ledger = lock_or_recover(&self.ledger);
            ledger.owed.take(&message.event_id);
            let said = said_by(message);
            ledger.handed.put(&message.event_id, said);
            // `put` keeps what is there: what it says now is what was handed.
            if let Some(kept) = ledger.handed.kept.get_mut(&message.event_id) {
                *kept = said;
            }
        }
    }

    /// A page of older messages shows `messages`. That hands over none of them (see
    /// [`Self::older_messages`]), but one that is told of as a count, because it does not
    /// count as the user's, has been seen now.
    pub(super) fn shown_back(&self, messages: &[Msg]) {
        let mut ledger = lock_or_recover(&self.ledger);
        for message in messages {
            if let Some(owed) = ledger.owed.kept.get_mut(&message.event_id) {
                owed.shown |= !owed.counts;
            }
        }
    }
}

#[cfg(test)]
mod tests;
