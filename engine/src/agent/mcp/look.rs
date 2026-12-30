//! A look at the room: its newest messages, and older ones until something known is reached or a
//! limit. From that follows which of them came since the last look. Where a message stands is not
//! enough: some are loaded later, and some change.

use std::collections::HashMap;
use std::time::Duration;

use futures::StreamExt;
use tokio::time::Instant;

use super::Server;
use super::ledger::{Anchor, Ledger};
use crate::agent::client::{ClientError, Conn};
use crate::agent::proto::{self, Code, Msg, Page};
use crate::locks::lock_or_recover;

/// How far a look at the room reads back when more came since the last one than one
/// read holds: so many pages of [`proto::READ_MAX`] messages, and for how long in all.
pub(super) const CATCH_UP_PAGES: usize = 5;

pub(super) const CATCH_UP: Duration = Duration::from_secs(20);

/// Messages from further back are looked up one by one before they count (see
/// [`Server::looked_up`]): so many at once, and for how long in all.
const LOOK_UPS: usize = 4;

pub(super) const LOOK_UP: Duration = Duration::from_secs(10);

/// How long until a `serve` that is busy is asked again.
const BUSY_PAUSE: Duration = Duration::from_millis(200);

/// The room's newest messages as [`Server::newest`] found them.
pub(super) struct Newest {
    pub(super) room_id: String,
    /// Oldest first, without holes.
    pub(super) messages: Vec<Msg>,
    /// So many of them, the oldest, come from pages of older messages. These do not hold
    /// an edit that was sent later: what each says now has to be looked up.
    pub(super) paged: usize,
    /// What stands before this event was not looked at. `None`: nothing does.
    left: Option<String>,
    /// The agent has said something in the room, that is all that is known of it, and it is
    /// not among the messages: whether they came before it or after it is not known.
    pub(super) unsure: bool,
}

impl Newest {
    /// The answer to a read, with nothing added yet.
    pub(super) fn read(room_id: String, messages: Vec<Msg>) -> Self {
        Self {
            room_id,
            paged: 0,
            left: messages.first().map(|oldest| oldest.event_id.clone()),
            unsure: false,
            messages,
        }
    }
}

/// What a look at the room came to.
pub(super) struct Look {
    /// Whether a look had shown anything before this one.
    pub(super) ever_before: bool,
    /// Of each message, whether it came since the last look: it is not known and stands
    /// after one that is (or none is known: all of it came since). Older messages
    /// loaded for the first time stand before all that is known: history. So is all
    /// that the first look shows.
    pub(super) came_since: Vec<bool>,
    /// The room showed nothing though it had before: it could not be loaded.
    pub(super) blank: bool,
}

impl Server {
    /// The room's newest messages: as many as one read holds. If none of them is known
    /// though others are, more came than that since the last look, and what stands before
    /// them is read as well, page by page: up to something that is known,
    /// [`CATCH_UP_PAGES`] or `until`. Whether that was enough is what [`Self::look`] finds
    /// out.
    pub(super) async fn newest(&self, until: Instant) -> Result<Newest, ClientError> {
        let (room_id, messages) = Conn::open(&self.config.socket)
            .await?
            .read(&self.room(), proto::READ_MAX)
            .await?;
        let mut newest = Newest::read(room_id, messages);
        if !self.knows_its_question(&newest, until).await {
            newest.unsure = true;
            return Ok(newest);
        }
        for _ in 0..CATCH_UP_PAGES {
            let before = newest.left.clone();
            let Some(before) = before.filter(|_| self.passed_over(&newest.messages)) else {
                break;
            };
            let Some(mut page) = self.page(&newest.room_id, &before, until).await else {
                break;
            };
            // (The server can tell the room in a slightly other order than the sync.)
            page.messages
                .retain(|older| !holds(&newest.messages, &older.event_id));
            let further = page.messages.first().map(|oldest| oldest.event_id.clone());
            newest.left = match (page.start, further.or(page.next)) {
                (true, _) => None,
                (false, Some(further)) => Some(further),
                // It says neither: what stands there is not known.
                (false, None) => break,
            };
            newest.paged += page.messages.len();
            page.messages.append(&mut newest.messages);
            newest.messages = page.messages;
        }
        Ok(newest)
    }

    /// The agent has said something in a room of which no look has shown anything (it was
    /// empty, or could not be loaded), and now so much stands there that `newest` does not
    /// hold it: what stands before it is no news, and everything behind it is. From here on
    /// both are known. False if that could not be found out.
    async fn knows_its_question(&self, newest: &Newest, until: Instant) -> bool {
        let Some(Anchor::After(asked)) = self.seen() else {
            return true;
        };
        if newest.messages.is_empty()
            || holds(&newest.messages, &asked)
            || !lock_or_recover(&self.ledger).known.kept.is_empty()
        {
            return true;
        }
        let mut before = asked.clone();
        for _ in 0..CATCH_UP_PAGES {
            let Some(page) = self.page(&newest.room_id, &before, until).await else {
                return false;
            };
            if page.start || !page.messages.is_empty() {
                let mut ledger = lock_or_recover(&self.ledger);
                for message in &page.messages {
                    ledger.known.put(&message.event_id, ());
                }
                ledger.known.put(&asked, ());
                return true;
            }
            let Some(next) = page.next else {
                return false;
            };
            before = next;
        }
        false
    }

    /// Of messages that [are not sure](Newest::unsure) to be news, only those from `from` on
    /// are taken, for news. What stands before them is a gap.
    pub(super) fn take_from(&self, newest: &mut Newest, from: usize) {
        if let Some(Anchor::After(asked)) = self.seen() {
            lock_or_recover(&self.ledger).known.put(&asked, ());
        }
        newest.messages.drain(..from.min(newest.messages.len()));
        newest.left = newest
            .messages
            .first()
            .map(|oldest| oldest.event_id.clone());
        newest.unsure = false;
    }

    /// The messages before `before`, a page of them. None by `until`, from a server that
    /// fails to give it, or from a `serve` that is too old: what is there without it has
    /// to do.
    pub(super) async fn page(&self, room: &str, before: &str, until: Instant) -> Option<Page> {
        let page = patiently(|| async move {
            let mut conn = Conn::open(&self.config.socket).await?;
            conn.page(room, before, proto::READ_MAX).await
        });
        let (_, page) = tokio::time::timeout_at(until, page).await.ok()?.ok()?;
        Some(page)
    }

    /// The messages `ids` as they stand now, by their ids. A message that comes from a page
    /// of older ones says what it said by then: an edit that was sent later is an event of
    /// its own, further on in the room. Each is asked for on its own, [`LOOK_UPS`] at a time
    /// and in this order; what is not in the answer could not be found out by `until`.
    pub(super) async fn looked_up(
        &self,
        room: &str,
        ids: Vec<String>,
        until: Instant,
    ) -> HashMap<String, Msg> {
        let look_up = |id: String| async move {
            let id = id.as_str();
            let look_up = patiently(|| async move {
                let conn = Conn::open(&self.config.socket).await?;
                conn.look_up(room, id).await
            });
            look_up.await.ok()
        };
        let mut looks = std::pin::pin!(
            futures::stream::iter(ids)
                .map(look_up)
                .buffer_unordered(LOOK_UPS)
        );
        let mut found = HashMap::new();
        while let Ok(Some(message)) = tokio::time::timeout_at(until, looks.next()).await {
            if let Some(message) = message {
                found.insert(message.event_id.clone(), message);
            }
        }
        found
    }

    /// `messages` come from a page of older ones and are to be shown: those that count as
    /// the user's word are made to say what they say now. One of which that cannot be found
    /// out is not taken as theirs.
    pub(super) async fn bring_up_to_date(&self, room: &str, messages: &mut [Msg]) {
        // (Without a user nobody's word counts for more than data.)
        if self.config.user().is_none() {
            return;
        }
        let counting = |message: &Msg| self.weigh(message).is_ok();
        let ids = messages.iter().rev().filter(|message| counting(message));
        let ids: Vec<String> = ids.map(|message| message.event_id.clone()).collect();
        if ids.is_empty() {
            return;
        }
        let mut now = self.looked_up(room, ids, Instant::now() + LOOK_UP).await;
        for message in messages.iter_mut().filter(|message| counting(message)) {
            match now.remove(&message.event_id) {
                Some(as_it_is) => replace(message, as_it_is),
                None => {
                    message.verified = false;
                    message.untrusted = Some(proto::EDITS_UNKNOWN.to_owned());
                }
            }
        }
    }

    /// Whether something may have come between what looks have shown so far and
    /// `messages`, the room's newest: something is known, and none of these.
    pub(super) fn passed_over(&self, messages: &[Msg]) -> bool {
        let ledger = lock_or_recover(&self.ledger);
        !ledger.known.kept.is_empty()
            && !messages
                .iter()
                .any(|message| ledger.known.has(&message.event_id))
    }

    /// A look at the room showed `newest`: its messages are known from now on. If they do
    /// not reach back to what was known before, there is a gap; and one that they reach
    /// over is none any more.
    pub(super) fn look(&self, newest: &Newest) -> Look {
        let messages = &newest.messages[..];
        let mut ledger = lock_or_recover(&self.ledger);
        let ever_before = !ledger.known.kept.is_empty();
        let from = ledger.sound_from(messages);
        let Ledger { known, gaps, .. } = &mut *ledger;
        gaps.retain(|gap| {
            !gap.owed.is_empty()
                || !holds(messages, &gap.first)
                || gap.open_in(messages, known).is_some()
        });
        let none_known = !messages.iter().any(|m| known.has(&m.event_id));
        if ever_before
            && none_known
            && let Some(oldest) = messages.first()
        {
            if let Some(left) = &newest.left {
                ledger.open(left.clone(), oldest.event_id.clone());
            }
            // What was the room's last message until now stands before all of these.
            for owed in ledger.owed.kept.values_mut() {
                owed.next.get_or_insert_with(|| oldest.event_id.clone());
            }
        }
        let mut after_known = ever_before && none_known;
        let mut came_since = vec![false; from];
        for (at, message) in messages.iter().enumerate().skip(from) {
            let known = ledger.known.has(&message.event_id);
            ledger.known.put(&message.event_id, ());
            after_known |= known;
            came_since.push(!known && after_known);
            if let Some(owed) = ledger.owed.kept.get_mut(&message.event_id) {
                owed.counts = self.weigh(message).is_ok();
                if owed.next.is_none() {
                    owed.next = messages.get(at + 1).map(|next| next.event_id.clone());
                }
            }
        }
        if let Some(last) = messages.last() {
            ledger.last = Some(last.event_id.clone());
        }
        Look {
            ever_before,
            came_since,
            blank: newest.unsure || (ever_before && messages.is_empty()),
        }
    }

    /// The room showed `message`: it is known.
    pub(super) fn know(&self, message: &Msg) {
        lock_or_recover(&self.ledger)
            .known
            .put(&message.event_id, ());
    }
}

/// What `ask` gets from `serve`. As long as that has no place for one more connection it is
/// asked again: for how long is the caller's to say.
async fn patiently<T, F>(ask: impl Fn() -> F) -> Result<T, ClientError>
where
    F: Future<Output = Result<T, ClientError>>,
{
    loop {
        match ask().await {
            Err(ClientError::Refused(refusal)) if refusal.code == Code::Busy => {
                tokio::time::sleep(BUSY_PAUSE).await;
            }
            answer => return answer,
        }
    }
}

/// `message` as it was looked up takes the place of what a page shows. (The reactions to it
/// are the page's: they are not looked up.)
fn replace(message: &mut Msg, as_it_is: Msg) {
    let reactions = std::mem::take(&mut message.reactions);
    *message = as_it_is;
    message.reactions = reactions;
}

/// Whether the message `id` is among `messages`.
pub(super) fn holds(messages: &[Msg], id: &str) -> bool {
    messages.iter().any(|message| message.event_id == id)
}

#[cfg(test)]
mod tests;
