//! Waiting for a message. A long wait is a row of short ones: each looks at the room anew and
//! listens for a while, and what ends it is handed over.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::Server;
use super::arguments::only;
use super::ledger::Anchor;
use super::look::{CATCH_UP, LOOK_UP, Newest, holds};
use crate::agent::client::{ClientError, Conn, Told};
use crate::agent::proto::{self, Code, Msg};

/// How long `wait_for_message` waits when it is not told.
pub(super) const WAIT_DEFAULT: u64 = 300;

/// The longest it waits.
pub(super) const WAIT_MAX: u64 = 600;

/// The most messages a wait hands over at once: of a longer backlog, the newest.
pub(super) const WAIT_MESSAGES: usize = 20;

/// How long a later part of a wait may take over the wait's end to look at the room.
const PART_SETUP: Duration = Duration::from_secs(2);

/// So often a wait takes the next ones in place of those that turned out to be no news.
const LOOK_UP_ROUNDS: usize = 3;

/// How long a wait pauses when a later part of it could not begin.
const PART_RETRY: Duration = Duration::from_secs(5);

/// What a part of a wait came to.
struct Part {
    /// What ends the wait, in the room's order: the newest [`WAIT_MESSAGES`] at most.
    found: Vec<Msg>,
    /// What would, too, and is older than those: each with the id of the message behind it.
    left_out: Vec<(Waiting, Option<String>)>,
    /// The wait has a point of its own.
    named: bool,
    /// What names the configured user as its sender without counting as theirs: by id,
    /// with the reason.
    doubted: Vec<(String, String)>,
    /// The room could not be loaded (see [`Look::blank`](super::look::Look::blank)).
    blank: bool,
    /// What is owed and could not be looked up: its id, and that of the message behind it.
    behind: Vec<(String, String)>,
}

/// Why a part of a wait could not look at the room, or broke off: what the agent is
/// told, whether trying again cannot help, and whether the part had looked at the
/// room before.
struct Broken {
    told: String,
    lasting: bool,
    looked: bool,
}

/// What a wait says when `serve` did not answer before the wait's end.
const NO_ANSWER: &str = "matrix-rat serve did not answer in time; try again";

impl Server {
    /// What a part of a wait is told, and whether it is for good: `serve` refused
    /// the room itself, or the request. Anything else (no `serve`, one that is
    /// stopping, busy or not ready, a listener it dropped) can be over in a moment.
    fn broken(&self, err: ClientError) -> Broken {
        let lasting = matches!(
            &err,
            ClientError::Refused(refusal) if matches!(
                refusal.code,
                Code::NotFound | Code::Ambiguous | Code::BadRequest | Code::TooLong
            )
        );
        Broken {
            told: self.told(err),
            lasting,
            looked: false,
        }
    }

    pub(super) async fn wait_for_message(
        &self,
        arguments: &Map<String, Value>,
        progress: &Progress,
    ) -> Result<Value, String> {
        only(arguments, &["timeout_seconds", "after_event_id"])?;
        let seconds = match arguments.get("timeout_seconds") {
            None | Some(Value::Null) => WAIT_DEFAULT,
            Some(seconds) => seconds
                .as_u64()
                .filter(|seconds| (1..=WAIT_MAX).contains(seconds))
                .ok_or_else(|| {
                    format!("\"timeout_seconds\" must be a whole number from 1 to {WAIT_MAX}")
                })?,
        };
        let after = match arguments.get("after_event_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(id)) if !id.is_empty() && id.len() <= proto::MAX_ID => Some(id),
            Some(_) => return Err("\"after_event_id\" must be an event id (a string)".to_owned()),
        };
        let deadline = Instant::now() + Duration::from_secs(seconds);

        // A long wait is a row of short ones, each of which looks at the room anew:
        // `serve` tells a listener what comes at the room's end and what changes,
        // not what is loaded later into a gap of the sync. A new look finds it, by
        // the same rules as the next call would.
        let mut found: Vec<Msg>;
        // What else there is, and whether the wait had a point of its own to the end.
        let mut left_out: Vec<(Waiting, Option<String>)> = Vec::new();
        let mut named = after.is_some();
        let mut doubted: Vec<String> = Vec::new();
        let mut first = true;
        // What kept the latest part from looking at the room, if it could not: a wait
        // that ends while `serve` is gone says so, not that nothing came. (Every part
        // sets it.)
        let mut failing: Option<String>;
        // Whether the room could be loaded when it was looked at last, and what could
        // not be looked up then.
        let mut blank = false;
        let mut behind: Vec<(String, String)> = Vec::new();
        loop {
            let part = (Instant::now() + self.relook).min(deadline);
            let looked = self.wait_part(after, first, part, deadline, seconds, progress);
            // No part waits for `serve` longer than the wait has (each of its
            // requests would wait minutes for a slow one).
            let (part_found, part_doubted) =
                match tokio::time::timeout_at(deadline + PART_SETUP, looked).await {
                    Ok(Ok(part)) => {
                        failing = None;
                        blank = part.blank;
                        behind = part.behind;
                        left_out = part.left_out;
                        named = part.named;
                        (part.found, part.doubted)
                    }
                    // Before the room was looked at there is nothing to wait on, and
                    // what cannot get better (the room is not the account's) does not
                    // get better by trying again: said at once.
                    Ok(Err(broken)) if (first && !broken.looked) || broken.lasting => {
                        return Err(broken.told);
                    }
                    // Once the room was looked at, a part that breaks off or cannot
                    // begin (the connection to Matrix is being started again, `serve`
                    // is busy or restarting) does not end a wait that went well so
                    // far: it is tried again until the wait's end.
                    Ok(Err(broken)) => {
                        failing = Some(broken.told);
                        tokio::time::sleep_until((Instant::now() + PART_RETRY).min(deadline)).await;
                        (Vec::new(), Vec::new())
                    }
                    Err(_) => {
                        failing = Some(NO_ANSWER.to_owned());
                        (Vec::new(), Vec::new())
                    }
                };
            first = false;
            found = part_found;
            for (id, _) in part_doubted {
                if !doubted.contains(&id) {
                    doubted.push(id);
                }
            }
            if !found.is_empty() || Instant::now() >= deadline {
                break;
            }
        }
        if found.is_empty()
            && let Some(told) = failing
        {
            return Err(told);
        }
        let mut answer = if found.is_empty() {
            json!({ "status": "nothing new", "messages": [] })
        } else {
            self.hand(&found);
            json!({ "status": "new", "messages": self.all_shown(&found) })
        };
        // A long backlog is not poured out at once. What is left out of a full answer counts
        // as seen, also what was owed (it would come with the next wait, after what is handed
        // over now), and `read_messages` has it. But a call that says itself from where has
        // seen nothing by that, and what an answer had room for was not looked up yet: the
        // next wait hands it over (it is owed).
        let mut earlier = 0;
        if named {
            for (it, next) in left_out {
                if let Waiting::As(message) = it {
                    self.put_off(&message, next);
                }
            }
        } else if found.len() == WAIT_MESSAGES {
            earlier = left_out.len();
            self.release(left_out.iter().map(|(it, _)| it.id()));
        }
        self.give_up(behind);
        let earlier = earlier + self.still_owed();
        if earlier > 0 {
            answer["earlier_messages_not_shown"] = earlier.into();
        }
        // What an earlier part could not take and a later one hands over does not count.
        doubted.extend(self.doubted_unshown());
        doubted.sort();
        doubted.dedup();
        // Nor does what `read_messages` has shown by reading back.
        doubted.retain(|id| !holds(&found, id) && !self.has_been_shown(id));
        Self::tell_doubted(&mut answer, doubted.len());
        self.tell_gap(&mut answer, None, blank);
        Ok(answer)
    }

    /// One part of a wait: looks at the room and listens until `part` is over, or
    /// longer (until `deadline` at most) while something found waits for a key.
    /// `first` is false for the later parts of one call.
    async fn wait_part(
        &self,
        after: Option<&String>,
        first: bool,
        part: Instant,
        deadline: Instant,
        seconds: u64,
        progress: &Progress,
    ) -> Result<Part, Broken> {
        // Listening comes first, so that nothing is missed between looking at what
        // is there and waiting for more.
        let mut listener = Conn::open(&self.config.socket)
            .await
            .map_err(|err| self.broken(err))?
            .listen(&self.room())
            .await
            .map_err(|err| self.broken(err))?;
        self.pin(listener.room_id());
        // (Well before this part would be cut off for taking too long.)
        let until = (Instant::now() + CATCH_UP).min(deadline + PART_SETUP / 2);
        let mut newest = self.newest(until).await.map_err(|err| self.broken(err))?;
        // So much came during the wait that the point the call named is no longer
        // among what is read: from here on it is as if none was named.
        let after = after.filter(|after| first || holds(&newest.messages, after));
        // (Said before the look counts: a call that is refused has shown nothing.)
        if after.is_some_and(|after| !holds(&newest.messages, after)) {
            return Err(Broken {
                told: format!(
                    "\"after_event_id\" is not among the latest {} messages of the room; \
                     call read_messages and use an event_id from there",
                    proto::READ_MAX
                ),
                lasting: true,
                looked: true,
            });
        }
        // Nobody can say what of it is news: then the call's own point does, and without one
        // it is as if the room could not be loaded. The next part tries again.
        if newest.unsure {
            match after {
                Some(after) => {
                    let at = newest.messages.iter().position(|m| m.event_id == *after);
                    self.take_from(&mut newest, at.unwrap_or(0));
                }
                None => newest.messages.clear(),
            }
        }
        let seen = self.seen();
        // (From here on nothing is waited for until all that was read is sorted: what a
        // look has shown is not news to the next one.)
        let look = self.look(&newest);
        let Newest {
            room_id,
            messages: latest,
            paged,
            ..
        } = newest;

        // Where a message stands in the room: what was read, in its order, and
        // behind it what is heard that was not read, as it comes.
        let mut heard: Vec<String> = Vec::new();
        let place = |id: &str, heard: &[String]| {
            latest
                .iter()
                .position(|message| message.event_id == id)
                .or_else(|| {
                    let behind = heard.iter().position(|known| known == id)?;
                    Some(latest.len() + behind)
                })
        };
        // Up to where the room has been seen: `None` for before all that was read.
        let seen_at = match &seen {
            Some(Anchor::After(id)) => place(id, &heard),
            // Looked at for the first time: what is there now is not news.
            None => latest.len().checked_sub(1),
        };
        // The point is not among what was read. So much came since that it is further
        // back, or it is gone for another reason (its sender is ignored now, and older
        // messages took the place of theirs): only what came since the last look is
        // news.
        let lost = seen.is_some() && seen_at.is_none() && after.is_none();
        // A room that has shown nothing yet is listened to in one piece: a new look
        // would take what came meanwhile for what the room held before, and there
        // is nothing known to tell a loaded message by anyway.
        let part = if seen.is_none() && latest.is_empty() {
            deadline
        } else {
            part
        };
        if seen.is_none()
            && let Some(newest) = latest.last()
        {
            self.set_seen(Anchor::After(newest.event_id.clone()));
        }

        let start = match after {
            // (It is among them, see above.)
            Some(after) => place(after, &heard).map_or(latest.len(), |at| at + 1),
            None => seen_at.map_or(0, |at| at + 1),
        };

        // What ends the wait, and what names the configured user as its sender
        // without counting as theirs (by id, with the reason).
        let mut found: Vec<Msg> = Vec::new();
        let mut doubted: Vec<(String, String)> = Vec::new();
        // A message is in one of the two or in neither, by what it says now: one
        // that changes (decrypted at last, edited, deleted) changes its place.
        let sort_in = |message: Msg, found: &mut Vec<Msg>, doubted: &mut Vec<(String, String)>| {
            found.retain(|known| known.event_id != message.event_id);
            doubted.retain(|(known, _)| *known != message.event_id);
            match self.weigh(&message) {
                Ok(()) => found.push(message),
                Err(Some(why)) => {
                    // At once, not at the end: a wait may be cancelled.
                    self.doubt(&message, false);
                    doubted.push((message.event_id, why));
                }
                Err(None) => self.settle(&message),
            }
        };
        for (at, message) in latest.iter().enumerate() {
            // What came since the room was seen (an answer missed in a gap of the sync
            // and loaded now, too) is owed from here on, until it is handed over or
            // left out. It is known now, so a later look could not tell that it is
            // news; and this wait can be cancelled, or called with a point of its own
            // that this stands before.
            let unseen = seen.is_some()
                && (look.came_since[at] || seen_at.is_some_and(|seen_at| at > seen_at));
            if unseen && !matches!(self.weigh(message), Err(None)) {
                self.owe(message, latest.get(at + 1));
            }
            // From where the room has been seen.
            // (Not what the agent has as it is, should the point not have moved
            // on with it; a call that names its own point is given all after it.)
            let fresh = at >= start
                && (!lost || look.came_since[at])
                && (after.is_some() || !self.has_as_it_is(message));
            if fresh {
                sort_in(message.clone(), &mut found, &mut doubted);
                continue;
            }
            // Before that, what is owed or changed is news, unless the call says itself
            // from where.
            if after.is_some() || seen.is_none() {
                continue;
            }
            if self.reopened(message) {
                sort_in(message.clone(), &mut found, &mut doubted);
            }
        }
        // What came from further back than the timeline goes is handed over as it is now, not
        // as a page shows it: looked up first, and what is not to be had is not handed over
        // but told as a gap. (Only as many as are handed over, the newest. All of it is owed
        // by now, so nothing is lost if this wait is cancelled meanwhile.)
        let mut unchecked: Vec<(Waiting, Option<String>)> = Vec::new();
        if after.is_none() {
            // A call that says itself from where is given nothing from before that.
            let owed = self.owed_behind(&latest).into_iter();
            unchecked.extend(owed.map(|(id, next)| (Waiting::Owed(id), Some(next))));
        }
        let next_of = |id: &str| {
            let at = latest.iter().position(|message| message.event_id == id)?;
            latest.get(at + 1).map(|next| next.event_id.clone())
        };
        let (from_pages, checked): (Vec<Msg>, Vec<Msg>) = found
            .into_iter()
            .partition(|message| holds(&latest[..paged], &message.event_id));
        found = checked;
        unchecked.extend(from_pages.into_iter().map(|message| {
            let next = next_of(&message.event_id);
            // (One that was handed over and seems to say something else now is not yet.)
            if after.is_none() {
                self.put_off(&message, next.clone());
            }
            (Waiting::As(Box::new(message)), next)
        }));
        let mut behind: Vec<(String, String)> = Vec::new();
        let until = (Instant::now() + LOOK_UP).min(deadline + PART_SETUP / 2);
        for _ in 0..LOOK_UP_ROUNDS {
            let room = WAIT_MESSAGES.saturating_sub(found.len());
            let batch = unchecked.split_off(unchecked.len().saturating_sub(room));
            if batch.is_empty() {
                break;
            }
            // (The newest first, should the time not do for all.)
            let ids = batch.iter().rev();
            let ids = ids.map(|(it, _)| it.id().to_owned()).collect();
            let mut now = self.looked_up(&room_id, ids, until).await;
            let mut failed = false;
            let newer = std::mem::take(&mut found);
            for (it, next) in batch {
                match (now.remove(it.id()), it) {
                    (Some(mut message), it) => {
                        if let Waiting::As(page) = it {
                            message.reactions = page.reactions;
                        }
                        // The page showed it without the edit that the agent has had.
                        if after.is_none() && self.has_as_it_is(&message) {
                            self.settle(&message);
                        } else {
                            sort_in(message, &mut found, &mut doubted);
                        }
                    }
                    (None, it) => {
                        failed = true;
                        let next = next.or_else(|| Some(latest.first()?.event_id.clone()));
                        let id = it.id().to_owned();
                        if let Waiting::As(message) = it {
                            self.put_off(&message, next.clone());
                        }
                        behind.extend(next.map(|next| (id, next)));
                    }
                }
            }
            found.extend(newer);
            if failed {
                break;
            }
        }
        // Once something is found while something else cannot be read yet: until
        // when its key may still come.
        let mut settle: Option<Instant> = None;
        loop {
            if found.is_empty() {
                // What was found is gone again (deleted): nothing is held out for,
                // and the part goes on as before it found anything.
                settle = None;
            } else {
                let unread = found.iter().any(|message| message.kind == "undecryptable")
                    || doubted.iter().any(|(_, why)| why == "undecryptable");
                if !unread {
                    break;
                }
                let settle = *settle.get_or_insert(Instant::now() + self.grace);
                if Instant::now() >= settle {
                    break;
                }
            }
            let until = settle.map_or(part, |settle| settle.min(deadline));
            tokio::select! {
                next = listener.next_told() => {
                    // The room was looked at: there is something to wait on.
                    let told = next.map_err(|err| Broken {
                        looked: true,
                        ..self.broken(err)
                    })?;
                    let (message, changed) = match told {
                        Told::New(message) => (message, false),
                        Told::Changed(message) => (message, true),
                        // What comes next is not to be told before what is missing:
                        // the next look, by the next part or the next wait, has both
                        // in their order.
                        Told::Gap => break,
                    };
                    let at = place(&message.event_id, &heard);
                    // Without a place, and told because it changed (`serve` had it
                    // before), or owed or handed over before: not at the room's end,
                    // but from further back than what was read. It is history, and
                    // it must not take the room back. (Not: known. Another call may
                    // have looked a moment ago.)
                    let old = at.is_none() && (changed || self.reopened(&message));
                    if at.is_none() && !old {
                        heard.push(message.event_id.clone());
                        // The first thing the room has ever shown: nothing before it
                        // could be missed, and what comes after it is news to any look.
                        if !look.ever_before && latest.is_empty() && self.seen().is_none() {
                            self.know(&message);
                            if self.weigh(&message).is_ok() {
                                self.owe(&message, None);
                            }
                            self.set_seen(Anchor::After(message.event_id.clone()));
                        }
                    }
                    // What stands before where the room has been seen is told
                    // again by `serve` when it changes, and for less (a sender
                    // trusted differently, history that could not be read at
                    // first). It is news only if it is being weighed already, was
                    // owed, or was handed over saying something else.
                    let weighed = found.iter().any(|known| known.event_id == message.event_id)
                        || doubted.iter().any(|(known, _)| *known == message.event_id);
                    let before = old || at.is_some_and(|at| at < start);
                    if before && !weighed && !self.reopened(&message) {
                        continue;
                    }
                    sort_in(message, &mut found, &mut doubted);
                }
                () = tokio::time::sleep_until(until) => break,
                () = progress.tick(seconds) => {}
            }
        }

        // In the room's order; a message from before `start` that changed comes
        // first.
        found.sort_by_key(|message| place(&message.event_id, &heard));
        // The newest are handed over.
        let too_many = found.len().saturating_sub(WAIT_MESSAGES);
        let mut left_out = unchecked;
        left_out.extend(found.drain(..too_many).map(|message| {
            let next = next_of(&message.event_id);
            (Waiting::As(Box::new(message)), next)
        }));
        // The room has been seen up to the last message handed over, if that is
        // further than before: never back (not for an earlier `after_event_id`, and
        // not for an older message that was decrypted late).
        let reached = found
            .iter()
            .filter_map(|message| Some((place(&message.event_id, &heard)?, &message.event_id)))
            .filter(|(at, _)| *at >= start)
            .max_by_key(|(at, _)| *at);
        // (Not while nothing is known of the room but what the agent has said: what came
        // between that and this is for the next look to find.)
        let only_heard = seen.is_some() && !look.ever_before && latest.is_empty();
        // (Where it is now, not where it was when the wait began: a read may have
        // moved it meanwhile, on or not as far.)
        let now_at = self
            .seen()
            .and_then(|Anchor::After(now)| place(&now, &heard));
        if let Some((at, id)) = reached
            && !only_heard
            && Some(at) > seen_at
            && Some(at) > now_at
        {
            self.set_seen(Anchor::After(id.clone()));
        }

        Ok(Part {
            found,
            left_out,
            named: after.is_some(),
            doubted,
            blank: look.blank,
            behind,
        })
    }
}

/// Tells the client that a call is still at work, if it asked to be told. A client
/// may take that as a reason not to give up on a long wait.
pub(super) struct Progress {
    pub(super) token: Option<Value>,
    pub(super) out: mpsc::Sender<String>,
    pub(super) every: Duration,
    pub(super) began: Instant,
    /// When to tell next. Kept here, not in the waiting: a wait waits for the next
    /// time anew after every message the room brings, and in a busy room it would
    /// never come.
    pub(super) next: Mutex<Instant>,
}

impl Progress {
    /// Waits for the next time to tell, and tells. Never returns without a token.
    async fn tick(&self, total: u64) {
        let Some(token) = &self.token else {
            return std::future::pending().await;
        };
        let next = *crate::locks::lock_or_recover(&self.next);
        tokio::time::sleep_until(next).await;
        *crate::locks::lock_or_recover(&self.next) = Instant::now() + self.every;
        let elapsed = (self.began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        let line = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": elapsed,
                "total": total,
                "message": "waiting for a message"
            }
        })
        .to_string();
        let _ = self.out.send(line).await;
    }
}

/// A message that would end a wait and is not handed over, or not yet.
enum Waiting {
    /// Owed from an earlier look, and too far back for this one: only its id was kept.
    Owed(String),
    /// As the look showed it.
    As(Box<Msg>),
}

impl Waiting {
    fn id(&self) -> &str {
        match self {
            Self::Owed(id) => id,
            Self::As(message) => &message.event_id,
        }
    }
}

#[cfg(test)]
mod tests;
