//! The rooms that somebody listens to: what of the worker's messages is news, and who is told.
//!
//! The worker tells the newest messages of a watched room again at every change. [`Seen`] knows
//! which of them were told already, and [`Watch`] keeps the listeners of one room.

use std::collections::{HashMap, VecDeque};

use tokio::sync::mpsc;
use tokio::time::Instant;

use super::handle::Reply;
use crate::agent::proto::{Msg, Refusal};

/// Messages of a watched room that are remembered as told.
const SEEN_MAX: usize = 1000;

/// A room being listened to: its id, and what happens in it from now on.
pub struct Listening {
    pub room_id: String,
    pub news: mpsc::Receiver<News>,
}

/// One thing a listener is told. The channel closing without an [`News::End`] means
/// the listener did not keep up and was dropped.
pub enum News {
    /// New at the room's end.
    Message(Box<Msg>),
    /// It was there before, and has changed.
    Changed(Box<Msg>),
    /// Something may be missing before the next message.
    Gap,
    End(Refusal),
}

/// The messages of a watched room that were told (or were there when the watch
/// began), with a mark of what each said.
#[derive(Default)]
pub(super) struct Seen {
    marks: HashMap<String, u64>,
    order: VecDeque<String>,
}

impl Seen {
    /// Whether `message` is new, or says something else than when it was noted last
    /// (edited, deleted, decrypted at last), or its sender is trusted differently
    /// (verified meanwhile, or no longer).
    fn note(&mut self, message: &Msg) -> bool {
        let mark = mark(message);
        match self.marks.get_mut(&message.event_id) {
            Some(known) if *known == mark => false,
            Some(known) => {
                *known = mark;
                true
            }
            None => {
                self.marks.insert(message.event_id.clone(), mark);
                self.order.push_back(message.event_id.clone());
                while self.order.len() > SEEN_MAX {
                    if let Some(oldest) = self.order.pop_front() {
                        self.marks.remove(&oldest);
                    }
                }
                true
            }
        }
    }
}

impl Seen {
    /// Notes all of `messages` (a room's newest, oldest first) and returns what of
    /// them is news: what is new at the room's end, and what changed (each with
    /// `true`). A message that was not known but stands before one that was is not
    /// news: it is history that was loaded meanwhile (a `read` that asked for more
    /// than was there), older than what has been told already.
    ///
    /// Also says whether something may be missing between what was known and these: none
    /// of them was, so more may have come than the worker tells at once.
    pub(super) fn sift(&mut self, messages: Vec<Msg>) -> (Vec<(Msg, bool)>, bool) {
        let newest_known = messages
            .iter()
            .rposition(|message| self.marks.contains_key(&message.event_id));
        let gap = newest_known.is_none() && !self.marks.is_empty() && !messages.is_empty();
        let news = messages
            .into_iter()
            .enumerate()
            .filter_map(|(at, message)| {
                let known = self.marks.contains_key(&message.event_id);
                let differs = self.note(&message);
                let news = differs && (known || newest_known.is_none_or(|newest| at > newest));
                news.then_some((message, known))
            })
            .collect();
        (news, gap)
    }
}

/// What a message says, and how far its sender is trusted, as one number.
fn mark(message: &Msg) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (
        &message.kind,
        &message.body,
        message.edited,
        message.truncated,
        &message.warning,
        message.verified,
        &message.untrusted,
    )
        .hash(&mut hasher);
    hasher.finish()
}

/// A room the worker was asked to watch.
#[derive(Default)]
pub(super) struct Watch {
    pub(super) seen: Seen,
    /// The worker has told the room's messages at least once (in this session).
    pub(super) told: bool,
    /// What was there before is noted, so what comes now is news. Not before the
    /// first sync of the session is through: what that brings is what was missed
    /// while `serve` was not running, not what is said now.
    pub(super) baseline: bool,
    /// Listeners waiting for the baseline, since when.
    pub(super) pending: Vec<(Instant, Reply<Listening>)>,
    pub(super) listeners: Vec<mpsc::Sender<News>>,
}

impl Watch {
    pub(super) fn attach(&mut self, room_id: &str, reply: Reply<Listening>, backlog: usize) {
        let (listener, news) = mpsc::channel(backlog.max(1));
        let listening = Listening {
            room_id: room_id.to_owned(),
            news,
        };
        // Gone meanwhile: nobody to listen.
        if reply.send(Ok(listening)).is_ok() {
            self.listeners.push(listener);
        }
    }

    /// From now on what the room's messages show is news, and those who waited for
    /// that are listening.
    pub(super) fn begin(&mut self, room_id: &str, backlog: usize) {
        self.baseline = true;
        for (_, reply) in std::mem::take(&mut self.pending) {
            self.attach(room_id, reply, backlog);
        }
    }

    /// Hands `message` to every listener, as one that `changed` or as new.
    pub(super) fn tell(&mut self, message: &Msg, changed: bool) {
        self.tell_all(|| {
            let message = Box::new(message.clone());
            if changed {
                News::Changed(message)
            } else {
                News::Message(message)
            }
        });
    }

    /// Hands what `news` makes to every listener that has room for it. One that has no
    /// room has not been reading for [`Limits::backlog`](crate::agent::serve::Limits::backlog)
    /// messages and is dropped: its connection sees the channel close.
    pub(super) fn tell_all(&mut self, news: impl Fn() -> News) {
        self.listeners
            .retain(|listener| match listener.try_send(news()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    tracing::warn!("agent: a listener that did not keep up was dropped");
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            });
    }

    pub(super) fn end(self, refusal: &Refusal) {
        for (_, reply) in self.pending {
            let _ = reply.send(Err(refusal.clone()));
        }
        for listener in self.listeners {
            let _ = listener.try_send(News::End(refusal.clone()));
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.pending.is_empty() && self.listeners.is_empty()
    }
}

#[cfg(test)]
mod tests;
