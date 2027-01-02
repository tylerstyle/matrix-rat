//! What the user does to a message that is there: a reaction, deleting it, and for one that could
//! not be sent, trying again or throwing it away.
//!
//! Changing the text of a message is sending, see [`super::sending`]. Pinning is in
//! [`crate::matrix::moderation`].

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use futures::{StreamExt, pin_mut};
use matrix_sdk::Room;
use matrix_sdk::ruma::{EventId, OwnedTransactionId};
use matrix_sdk::send_queue::SendHandle;
use matrix_sdk_ui::timeline::{
    self, EventSendState, EventTimelineItem, RedactError, SendTarget, Timeline, TimelineEventItemId,
};

use super::to_send::Went;
use super::{NOT_IN_THIS_ROOM, Timelines, is_joined, refused};
use crate::locks::lock_or_recover;
use crate::matrix::direct::{Blocked, Door};
use crate::matrix::held_up::Kind;
use crate::matrix::outbox::Outbox;
use crate::matrix::{MatrixCmd, MatrixEvent, Owed, SdkResult};
use crate::model::ItemRef;
use crate::rt;
use crate::time::Instant;

/// How long a message that is in the send queue may take to be in the timeline as well.
const THERE_WITHIN: Duration = Duration::from_secs(2);

impl Timelines {
    /// Reactions, deletions, and trying again or discarding what could not be sent;
    /// called from `handle_in_session` on the heap (see there).
    pub(super) async fn handle_change(&mut self, command: MatrixCmd) {
        #[expect(
            clippy::wildcard_enum_match_arm,
            reason = "only called from handle_in_session for reactions, deletions, retries and \
                      discards"
        )]
        match command {
            MatrixCmd::ToggleReaction {
                room_id,
                item,
                key,
                shortcode,
            } => {
                let on_its_way = self.beside.goes(&room_id);
                let extra = shortcode
                    .as_deref()
                    .and_then(crate::matrix::emotes::reaction_shortcode);
                let timeline = match self.active_timeline(&room_id).await {
                    Ok((timeline, _)) => timeline,
                    Err(err) => return self.fail("Could not react", err),
                };
                // Taking a reaction back is not queued: it is sent at once, and on a
                // failure the SDK puts it back. The toast says which it was.
                let target = item_id(&item);
                let ours = match &target {
                    Ok(target) => our_reaction(&timeline, target, &key).await,
                    Err(_) => None,
                };
                // One that was refused, which the chat shows while the timeline does not know of it.
                let is_refused = match &target {
                    Ok(TimelineEventItemId::EventId(event)) if ours.is_none() => {
                        let kind = Kind::Reaction(key.clone());
                        let room = timeline.room().room_id();
                        self.queues.refused(room, event, &kind)
                    }
                    _ => false,
                };
                let what = if ours.is_some() || is_refused {
                    "Could not remove the reaction"
                } else {
                    "Could not react"
                };
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                let door = self.door.clone();
                self.spawn(what, async move {
                    let _on_its_way = on_its_way;
                    let target = target?;
                    // (It is not given up halfway: the SDK would not put it back then.)
                    if ours == Some(false) {
                        door.check_live(timeline.room())
                            .map_err(|blocked| anyhow!(blocked))?;
                    } else if is_refused {
                        take_back_unknown(&timeline, &target, &key, &door).await?;
                        tried(&outbox, timeline.room());
                        return Ok(());
                    } else if ours.is_none() {
                        would_go(timeline.room(), &left, &outbox)?;
                    }
                    timeline
                        .toggle_reaction_with_extra_content(&target, &key, extra)
                        .await
                        .sdk()?;
                    if ours == Some(true) {
                        // Taking back a reaction that failed aborts it, which only wakes
                        // the room's queue: after a failure taken as passing it is
                        // stopped, and what was held up behind it would wait for its pause.
                        tried(&outbox, timeline.room());
                    }
                    Ok(())
                });
            }
            MatrixCmd::Redact {
                room_id,
                item,
                reason,
            } => {
                let on_its_way = self.beside.goes(&room_id);
                let cache = self.pinned_cache.clone();
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                let (went, noted) = (self.went.clone(), self.noted.clone());
                let rid = room_id.clone();
                let clean_reason = reason
                    .as_deref()
                    .map(crate::text::sanitize)
                    .filter(|s| !crate::text::is_blank(s));
                // A message that is on its way is in the live timeline alone, also if the user has
                // just gone to an older part of the room.
                let is_on_its_way = matches!(item, ItemRef::Transaction(_));
                let what = "Could not delete";
                let answer = MatrixEvent::NotDeleted(item.clone());
                let mut unless_deleted = Owed::new(self.events.clone(), answer);
                let work = move |timeline: Arc<Timeline>| async move {
                    let _on_its_way = on_its_way;
                    let target = item_id(&item)?;
                    // The deletion of what is at the server goes through the queue. (What never
                    // went is just taken out.)
                    if !is_on_its_way {
                        would_go(timeline.room(), &left, &outbox)?;
                    }
                    delete(&timeline, &went, &target, clean_reason.as_deref())
                        .await
                        .sdk()?;
                    unless_deleted.owe_nothing();
                    noted.is_deleted(&item);
                    match item {
                        // If it failed with an error taken as passing, the room's queue is
                        // stopped: taking it out only wakes the queue, and what was held up behind
                        // it would wait for its pause. (Whether it had failed is not asked: it may
                        // in the last moment.)
                        ItemRef::Transaction(_) => tried(&outbox, timeline.room()),
                        ItemRef::Event(id) => {
                            lock_or_recover(&cache).invalidate_room_event(&rid, &id);
                        }
                    }
                    Ok(())
                };
                if is_on_its_way {
                    self.with_timeline(&room_id, what, work).await;
                } else {
                    self.with_active_timeline(&room_id, what, work).await;
                }
            }
            MatrixCmd::Retry { room_id, item } => {
                let (outbox, left) = (self.outbox.clone(), self.left.clone());
                let door = self.door.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not retry",
                    move |timeline| async move {
                        let wanted = item_id(&item)?;
                        check_fence(&door)?;
                        would_go(timeline.room(), &left, &outbox)?;
                        let parts = failed_parts(&timeline, &wanted, true).await;
                        let unknown = unknown_parts(&timeline, &wanted, true, &parts).await?;
                        let mut each = Each::default();
                        for target in parts {
                            each.add(timeline.retry_send(&wanted, target).await.sdk());
                        }
                        for (_, request) in unknown {
                            each.add(request.unwedge().await.sdk().map(|()| true));
                        }
                        // The SDK stops a room's queue after a failure it takes as
                        // passing, such as a network error (matrix-sdk 0.21.0; not after
                        // the others): nothing would be tried before its pause is over.
                        each.end(|| tried(&outbox, timeline.room()))
                    },
                )
                .await;
            }
            MatrixCmd::Discard { room_id, item } => {
                let (outbox, noted) = (self.outbox.clone(), self.noted.clone());
                let door = self.door.clone();
                self.with_active_timeline(
                    &room_id,
                    "Could not discard",
                    move |timeline| async move {
                        let wanted = item_id(&item)?;
                        check_fence(&door)?;
                        let parts = failed_parts(&timeline, &wanted, false).await;
                        let unknown = unknown_parts(&timeline, &wanted, false, &parts).await?;
                        let mut each = Each::default();
                        for target in parts {
                            let is_change = matches!(target, SendTarget::Edit);
                            let is_out = each.add(timeline.abort_send(&wanted, target).await.sdk());
                            if is_change && is_out {
                                noted.is_over(&item);
                            }
                        }
                        for (kind, request) in unknown {
                            let is_out = each.add(request.abort().await.sdk());
                            if kind == Some(Kind::Edit) && is_out {
                                noted.is_over(&item);
                            }
                        }
                        // Aborting only wakes the room's queue: after a failure taken as
                        // passing it is stopped, and what waits behind would wait for its pause.
                        each.end(|| tried(&outbox, timeline.room()))
                    },
                )
                .await;
            }
            command => command.has_no_arm(),
        }
    }
}

/// The user tried something in `room` again, or took it back: what waits there need not wait for the
/// end of a pause any more.
fn tried(outbox: &Outbox, room: &Room) {
    outbox.tell(crate::matrix::outbox::Input::TryAgain(
        room.room_id().to_owned(),
    ));
}

/// What `Retry` and `Discard` say when what failed has gone out or gone since.
const NOTHING_WAITS: &str = "nothing waits to be sent here any more";

/// What becomes of the parts of a message that are tried again or thrown away. If that fails for one, the
/// others are dealt with all the same, and what waits behind them goes on.
#[derive(Default)]
struct Each {
    any: bool,
    /// The first one.
    error: Option<anyhow::Error>,
}

impl Each {
    /// One more: whether it was there to be changed, or why that failed. Says whether it is changed.
    fn add(&mut self, done: Result<bool>) -> bool {
        let is_done = match done {
            Ok(is_done) => is_done,
            Err(err) => {
                self.error.get_or_insert(err);
                false
            }
        };
        self.any |= is_done;
        is_done
    }

    /// That was all. If any was changed, the room `goes_on`.
    fn end(self, goes_on: impl FnOnce()) -> Result<()> {
        if self.any {
            goes_on();
        }
        match self.error {
            Some(err) => Err(err),
            None if self.any => Ok(()),
            None => bail!(NOTHING_WAITS),
        }
    }
}

/// What of the item `wanted` could not be sent: the item itself (only with `message`),
/// our edit of it, our deletion of it, our reactions to it. Empty when the item is not
/// in the timeline.
async fn failed_parts(
    timeline: &Timeline,
    wanted: &TimelineEventItemId,
    message: bool,
) -> Vec<SendTarget> {
    let failed = |state: Option<&EventSendState>| {
        matches!(state, Some(EventSendState::SendingFailed { .. }))
    };
    let own = timeline.room().own_user_id().to_owned();
    let Some(event) = find_event(timeline, wanted).await else {
        return Vec::new();
    };
    let mut parts = Vec::new();
    if message && failed(event.send_state()) {
        parts.push(SendTarget::Event);
    }
    if failed(event.edit_send_state()) {
        parts.push(SendTarget::Edit);
    }
    if failed(event.redaction_send_state()) {
        parts.push(SendTarget::Redaction);
    }
    for (key, senders) in event.reactions().iter() {
        if senders
            .get(&own)
            .is_some_and(|info| failed(info.send_state.as_ref()))
        {
            parts.push(SendTarget::Reaction { key: key.clone() });
        }
    }
    parts
}

/// What of the message `wanted` was refused and is in the send queue, without the timeline knowing it:
/// all that is not among `parts`, which that says ([`failed_parts`]). The message itself, which has no
/// kind, only with `message`.
async fn unknown_parts(
    timeline: &Timeline,
    wanted: &TimelineEventItemId,
    message: bool,
    parts: &[SendTarget],
) -> Result<Vec<(Option<Kind>, SendHandle)>> {
    let mut refused = refused::in_the_queue(timeline.room(), wanted).await?;
    refused.retain(|(kind, _)| {
        let is_it = |part: &SendTarget| match (part, kind) {
            (SendTarget::Event, None)
            | (SendTarget::Edit, Some(Kind::Edit))
            | (SendTarget::Redaction, Some(Kind::Deletion)) => true,
            (SendTarget::Reaction { key }, Some(Kind::Reaction(wanted))) => key == wanted,
            _ => false,
        };
        (message || kind.is_some()) && !parts.iter().any(is_it)
    });
    Ok(refused)
}

/// Takes back our reaction with `key` to `target`, which was refused without the timeline knowing it. If it
/// is not in the send queue any more, somebody else was faster, and nothing is left to do: the user wants it
/// gone, so none must be added.
async fn take_back_unknown(
    timeline: &Timeline,
    target: &TimelineEventItemId,
    key: &str,
    door: &Door,
) -> Result<()> {
    check_fence(door)?;
    let refused = unknown_parts(timeline, target, false, &[]).await?;
    let wanted = Some(Kind::Reaction(key.to_owned()));
    let is_it = |(kind, _): &(Option<Kind>, SendHandle)| *kind == wanted;
    if let Some((_, request)) = refused.into_iter().find(is_it) {
        request.abort().await.sdk()?;
    }
    Ok(())
}

/// Before something is changed in the send queue past the timeline.
fn check_fence(door: &Door) -> Result<()> {
    if door.is_fenced() {
        bail!(Blocked::Fenced);
    }
    Ok(())
}

/// Our reaction with `key` to the item `target`, as far as the timeline shows: `None`
/// where there is none (toggling adds one), else whether it could not be sent
/// (toggling takes it back).
async fn our_reaction(
    timeline: &Timeline,
    target: &TimelineEventItemId,
    key: &str,
) -> Option<bool> {
    let own = timeline.room().own_user_id().to_owned();
    let event = find_event(timeline, target).await?;
    let info = event.reactions().get(key)?.get(&own)?;
    Some(matches!(
        info.send_state,
        Some(EventSendState::SendingFailed { .. })
    ))
}

/// Deletes `target`. The app may know of a message in the send queue before the timeline does,
/// which hears of it a moment later: that is waited for, as the user wants it gone. And the app may
/// call a message by its number there for a moment longer than the timeline does. That forgets it if
/// what comes back from the server does not say it: then `went` knows which message it was.
async fn delete(
    timeline: &Timeline,
    went: &Went,
    target: &TimelineEventItemId,
    reason: Option<&str>,
) -> Result<(), timeline::Error> {
    let TimelineEventItemId::TransactionId(number) = target else {
        return timeline.redact(target, reason).await;
    };
    let is_missing = |done: &Result<(), timeline::Error>| {
        matches!(
            done,
            Err(timeline::Error::RedactError(RedactError::ItemNotFound(_)))
        )
    };
    let goes = async || {
        let done = timeline.redact(target, reason).await;
        match went.sent_as(number) {
            Some(sent) if is_missing(&done) => {
                let sent = TimelineEventItemId::EventId(sent);
                timeline.redact(&sent, reason).await
            }
            _ => done,
        }
    };
    let done = goes().await;
    if !is_missing(&done) {
        return done;
    }
    let until = Instant::now() + THERE_WITHIN;
    let (_, news) = timeline.subscribe().await;
    pin_mut!(news);
    loop {
        let done = goes().await;
        if !is_missing(&done) || !matches!(rt::timeout_at(until, news.next()).await, Ok(Some(_))) {
            return done;
        }
    }
}

/// The item `id` of `timeline`, local echo or not, if it is there.
async fn find_event(timeline: &Timeline, id: &TimelineEventItemId) -> Option<EventTimelineItem> {
    timeline
        .items()
        .await
        .iter()
        .filter_map(|item| item.as_event())
        .find(|event| event.identifier() == *id)
        .cloned()
}

fn item_id(item: &ItemRef) -> Result<TimelineEventItemId> {
    Ok(match item {
        ItemRef::Event(id) => TimelineEventItemId::EventId(
            EventId::parse(id).map_err(|_| anyhow!("invalid event id"))?,
        ),
        ItemRef::Transaction(id) => {
            TimelineEventItemId::TransactionId(OwnedTransactionId::from(id.as_str()))
        }
    })
}

/// Before something is put into the send queue of `room`, or tried again there: whether it would ever
/// go out. If not, it would wait there without a word, so the user is told why instead.
fn would_go(
    room: &Room,
    left: &crate::matrix::left::LeftRooms,
    outbox: &Outbox,
) -> anyhow::Result<()> {
    if !is_joined(room, left) {
        bail!(NOT_IN_THIS_ROOM);
    }
    match outbox.broken_for_good() {
        Some(why) => bail!(why),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests;
