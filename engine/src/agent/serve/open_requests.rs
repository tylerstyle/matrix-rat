//! The requests that the worker has not answered yet, and who waits for each.
//!
//! Every request to the worker has a number, and the worker's answer quotes it. Kept here is what
//! was asked under that number ([`Open`]): where the answer goes, and what the request holds for
//! as long as it is open. A request that was answered, refused or given up is not here any more,
//! so an answer that comes all the same finds nobody and does no harm.
//!
//! All kinds are in one table, so what is the same for each of them stands here once: how many
//! may be open together, how they are refused, whether somebody still waits. Where the kinds
//! differ, [`Open`] says how, and for a new one the compiler asks.
//!
//! How a request begins is in `hub.rs`, and what a client can ask at all is in `handle.rs`.
//! Rooms that somebody listens to are no requests: they have no end of their own, and are in
//! `listeners.rs`.

use std::collections::{BTreeMap, HashMap};

use tokio::sync::OwnedSemaphorePermit;

use super::handle::{FindReply, ReactReply, ReadReply, Reply, Transfer, busy};
use crate::agent::proto::{self, Code, Refusal};
use crate::matrix::AgentEvent;

/// Requests the worker is busy with at once, of all kinds together.
const MAX_OPEN: usize = 64;

/// What was asked of the worker, and where the answer goes.
pub(super) enum Open {
    /// A text on its way into a room, also as an answer to a message.
    Text(Reply<String>),
    /// A file on its way into a room. (The worker has the place that it takes.)
    Upload(Reply<String>),
    /// A message being changed.
    Edit {
        room_id: String,
        reply: Reply<String>,
    },
    /// Messages being read: the newest, or those before one of them.
    Read { room_id: String, reply: ReadReply },
    /// A reaction being added.
    React { room_id: String, reply: ReactReply },
    /// A message being looked up for its file.
    Find { room_id: String, reply: FindReply },
    /// A file being fetched, with the place that it takes.
    Fetch {
        reply: Reply<Transfer>,
        place: OwnedSemaphorePermit,
    },
}

// (Sending into a `Reply` fails if whoever asked has gone: then nobody has to be told.)
impl Open {
    /// Tells whoever asked what the worker answered. The request itself comes back if that was
    /// no answer to it, but to another kind of request.
    fn answer(self, event: AgentEvent) -> Result<(), Self> {
        let failed = |reason: String| Refusal::failed(&reason);
        match (self, event) {
            (Self::Text(reply) | Self::Upload(reply), AgentEvent::Sent { result, .. }) => {
                drop(reply.send(result.map_err(failed).and_then(|id| handed_out(&id))));
            }
            // The message keeps its id; that of the edit is nobody's business.
            (Self::Edit { room_id, reply }, AgentEvent::Sent { result, .. }) => {
                drop(reply.send(result.map(|_| room_id).map_err(failed)));
            }
            (Self::Read { room_id, reply }, AgentEvent::Read { result, .. }) => {
                drop(reply.send(result.map(|page| (room_id, page)).map_err(failed)));
            }
            (Self::React { room_id, reply }, AgentEvent::Reacted { result, .. }) => {
                drop(reply.send(result.map(|already| (room_id, already)).map_err(failed)));
            }
            (Self::Find { room_id, reply }, AgentEvent::Found { result, .. }) => {
                drop(reply.send(result.map(|found| (room_id, found)).map_err(failed)));
            }
            (Self::Fetch { reply, place }, AgentEvent::Fetched { result, .. }) => {
                let transfer = |bytes| Transfer { bytes, place };
                drop(reply.send(result.map(transfer).map_err(failed)));
            }
            // Each kind by its name: a new one has to say above what answers it.
            (
                open @ (Self::Text(_)
                | Self::Upload(_)
                | Self::Edit { .. }
                | Self::Read { .. }
                | Self::React { .. }
                | Self::Find { .. }
                | Self::Fetch { .. }),
                _,
            ) => return Err(open),
        }
        Ok(())
    }

    /// Tells whoever asked that nothing comes of it, and why.
    fn refuse(self, why: Refusal) {
        match self {
            Self::Text(reply) | Self::Upload(reply) | Self::Edit { reply, .. } => {
                drop(reply.send(Err(why)));
            }
            Self::Read { reply, .. } => drop(reply.send(Err(why))),
            Self::React { reply, .. } => drop(reply.send(Err(why))),
            Self::Find { reply, .. } => drop(reply.send(Err(why))),
            Self::Fetch { reply, .. } => drop(reply.send(Err(why))),
        }
    }

    /// Whoever asked does not wait any more.
    fn asker_is_gone(&self) -> bool {
        match self {
            Self::Text(reply) | Self::Upload(reply) | Self::Edit { reply, .. } => reply.is_closed(),
            Self::Read { reply, .. } => reply.is_closed(),
            Self::React { reply, .. } => reply.is_closed(),
            Self::Find { reply, .. } => reply.is_closed(),
            Self::Fetch { reply, .. } => reply.is_closed(),
        }
    }

    /// Whether the worker is to stop with it once nobody waits for it: with whatever has to do
    /// with a file, which is large and takes one of few places. A text, an edit or a reaction
    /// goes on: cut off half-way, nobody could say whether it is in the room.
    fn stops_with_its_asker(&self) -> bool {
        match self {
            Self::Upload(_) | Self::Find { .. } | Self::Fetch { .. } => true,
            Self::Text(_) | Self::Edit { .. } | Self::Read { .. } | Self::React { .. } => false,
        }
    }

    /// What the logs may say of it.
    fn kind(&self) -> &'static str {
        match self {
            Self::Text(_) => "sends",
            Self::Upload(_) => "uploads",
            Self::Edit { .. } => "edits",
            Self::Read { .. } => "reads",
            Self::React { .. } => "reactions",
            Self::Find { .. } => "finds",
            Self::Fetch { .. } => "fetches",
        }
    }
}

/// The id of a message that was sent, if it can be handed out as it is.
fn handed_out(event_id: &str) -> Result<String, Refusal> {
    proto::clean_id(event_id).ok_or_else(|| {
        Refusal::new(
            Code::Failed,
            "the message was sent, but the server named it with an id that cannot be handed out",
        )
    })
}

/// All open requests, by their numbers.
#[derive(Default)]
pub(super) struct OpenRequests {
    open: HashMap<u64, Open>,
    /// The number that was given last. None is given twice for as long as `serve` runs, also
    /// not in another session: a late answer must never find a request that it does not mean.
    last: u64,
}

/// Hand-written: how many of each kind there are, and nothing of them.
impl std::fmt::Debug for OpenRequests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for open in self.open.values() {
            *kinds.entry(open.kind()).or_default() += 1;
        }
        let mut map = f.debug_map();
        for (kind, count) in kinds {
            map.entry(&format_args!("{kind}"), &count);
        }
        map.finish()
    }
}

impl OpenRequests {
    /// A number for the next request, unless the worker is busy with too many. Whoever has gone
    /// away counts until [`Self::forget_gone`] or [`Self::give_up`] has taken the request out.
    pub(super) fn number(&mut self) -> Result<u64, Refusal> {
        if self.open.len() >= MAX_OPEN {
            return Err(busy());
        }
        self.last += 1;
        Ok(self.last)
    }

    /// The worker has the request with this [number](Self::number).
    pub(super) fn insert(&mut self, number: u64, open: Open) {
        self.open.insert(number, open);
    }

    /// The worker has answered the request `number`: it is told on, and the request is over. An
    /// answer to a request that is not open any more is dropped, and so is one that does not fit
    /// what was asked under its number.
    pub(super) fn answered(&mut self, number: u64, event: AgentEvent) {
        if let Some(open) = self.open.remove(&number)
            && let Err(open) = open.answer(event)
        {
            self.open.insert(number, open);
        }
    }

    /// None of them will be answered: everybody who waits is told `why`.
    pub(super) fn refuse_all(&mut self, why: &Refusal) {
        for (_, open) in self.open.drain() {
            open.refuse(why.clone());
        }
    }

    /// Takes out what nobody waits for any more and the worker need not go on with: their
    /// numbers, for [`AgentCmd::GiveUp`](crate::matrix::AgentCmd::GiveUp). The place of a file
    /// is free again.
    pub(super) fn give_up(&mut self) -> Vec<u64> {
        self.open
            .extract_if(|_, open| open.stops_with_its_asker() && open.asker_is_gone())
            .map(|(number, _)| number)
            .collect()
    }

    /// Forgets the others that nobody waits for any more. The worker goes on with them, and its
    /// answer finds nobody.
    pub(super) fn forget_gone(&mut self) {
        self.open
            .retain(|_, open| open.stops_with_its_asker() || !open.asker_is_gone());
    }
}

#[cfg(test)]
mod tests;
