//! Read and unread: marking a room as read up to its newest message, and the mark "unread" that
//! the user sets on a room by hand ([`UnreadFlags`]).
//!
//! What other people have read is in [`crate::matrix::receipts`], and what is unread in the
//! threads of a room in [`crate::matrix::threads`].

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use matrix_sdk::Room;
use matrix_sdk::ruma::api::client::receipt::create_receipt::v3::ReceiptType;
use matrix_sdk_ui::timeline::Timeline;
use tokio::sync::mpsc::UnboundedSender;

use super::building::{NOT_OPENED, room_timeline};
use super::{PAGE, is_joined};
use crate::logsafe;
use crate::matrix::direct::Door;
use crate::matrix::reason::explain;
use crate::matrix::{MatrixEvent, SdkResult, paging};
use crate::rt;

pub(super) fn receipt_type(public: bool) -> ReceiptType {
    if public {
        ReceiptType::Read
    } else {
        ReceiptType::ReadPrivate
    }
}

/// Remembers that what `timeline` shows, of a room or its thread `root`, was read here: the
/// receipt comes back from the server later, if it gets there at all.
pub(super) async fn note_read(
    timeline: &Timeline,
    root: Option<&str>,
    read_here: &crate::matrix::notify::ReadHere,
) {
    if let Some(newest) = timeline.latest_event_id().await {
        read_here.read(timeline.room().room_id(), root, newest);
    }
}

/// Marks `rooms` as read, one after the other, and says how many could not be. One whose
/// timeline is open comes with it. A room for which the server does not answer `within` that time
/// counts as one that could not be, and does not hold up the others. Nor does one that the write fence
/// of `door` keeps from being opened.
pub(super) async fn mark_rooms_read(
    door: &Door,
    rooms: Vec<(Room, Option<Arc<Timeline>>)>,
    receipt: ReceiptType,
    flags: &UnreadFlags,
    left: &crate::matrix::left::LeftRooms,
    read_here: &crate::matrix::notify::ReadHere,
    within: Duration,
) -> usize {
    let mut failed = 0;
    for (room, open) in rooms {
        if !is_joined(&room, left) {
            continue;
        }
        let marking = async {
            #[cfg_attr(
                target_family = "wasm",
                expect(
                    clippy::arc_with_non_send_sync,
                    reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
                )
            )]
            let timeline = match open {
                Some(timeline) => timeline,
                None => {
                    let opened = door.unless_fenced(|| room_timeline(door, &room)).await;
                    Arc::new(opened.map_err(|blocked| anyhow!("{NOT_OPENED}: {blocked}"))??)
                }
            };
            mark_room_read(&timeline, receipt.clone(), flags, left, read_here).await
        };
        let why = match rt::timeout(within, marking).await {
            Ok(Ok(())) => continue,
            Ok(Err(err)) => logsafe::kind_any(&err),
            Err(_) => logsafe::TIMED_OUT,
        };
        tracing::debug!(%why, "could not mark a room as read");
        failed += 1;
    }
    failed
}

/// Marks a room as read up to its newest message: the receipt (public or private),
/// the read marker (`m.fully_read`, which only the user's own clients see: it is
/// where the "new" line of the next visit comes from) and the "marked as unread"
/// flag, which is taken back. Each is only sent if it changes something, and each
/// is tried whatever became of the others. Nothing is sent once the account is no
/// longer joined to the room (a left room answers receipts with 403).
pub(super) async fn mark_room_read(
    timeline: &Timeline,
    receipt: ReceiptType,
    flags: &UnreadFlags,
    left: &crate::matrix::left::LeftRooms,
    read_here: &crate::matrix::notify::ReadHere,
) -> Result<()> {
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    // In line behind a mark that is still on its way to the server.
    flags.set(timeline.room().clone(), false);
    // A timeline opened just for this (see `MarkRoomsRead`) may hold nothing yet:
    // the room list keeps a single event per room, and that one may not be a
    // message. Without a newest event the SDK sends no receipt and says nothing, so
    // fetch a page first; and if there still is none, say so rather than report a
    // room as read that the server goes on counting as unread.
    if timeline.latest_event_id().await.is_none() {
        if let Err(err) = paging::backwards(timeline, PAGE).await {
            tracing::debug!(why = %logsafe::kind(&err), "could not load messages to mark as read");
        }
        if !is_joined(timeline.room(), left) {
            return Ok(());
        }
        if timeline.latest_event_id().await.is_none() {
            // If no visible timeline item exists (e.g. a server that omits ignored events
            // from timeline pagination), fall back to the room's latest event or raw history
            // so marking as read still clears server unread counts.
            let room = timeline.room();
            if let Some(event_id) = fallback_latest_event_id(room).await {
                use matrix_sdk::ruma::events::receipt::ReceiptThread;
                if !is_joined(room, left) {
                    return Ok(());
                }
                read_here.read(room.room_id(), None, event_id.clone());
                let r = room
                    .send_single_receipt(receipt, ReceiptThread::Unthreaded, event_id.clone())
                    .await;
                if !is_joined(room, left) {
                    return Ok(());
                }
                let m = room
                    .send_single_receipt(
                        ReceiptType::FullyRead,
                        ReceiptThread::Unthreaded,
                        event_id,
                    )
                    .await;
                r.sdk()?;
                m.sdk()?;
                return Ok(());
            }
            bail!("no message to mark as read");
        }
    }
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    note_read(timeline, None, read_here).await;
    let receipt = timeline.mark_as_read(receipt).await;
    if !is_joined(timeline.room(), left) {
        return Ok(());
    }
    let marker = timeline.mark_as_read(ReceiptType::FullyRead).await;
    receipt.sdk()?;
    marker.sdk()?;
    Ok(())
}

/// Finds the newest event id in `room` when its timeline holds no visible message items.
async fn fallback_latest_event_id(room: &Room) -> Option<matrix_sdk::ruma::OwnedEventId> {
    if room.state() != matrix_sdk::RoomState::Joined {
        return None;
    }
    if let Some(id) = std::ops::Deref::deref(room).latest_event().event_id() {
        return Some(id);
    }
    let options = matrix_sdk::room::MessagesOptions::backward();
    match room.messages(options).await {
        Ok(page) => page
            .chunk
            .iter()
            .find_map(|event| event.event_id().map(ToOwned::to_owned)),
        Err(err) => {
            tracing::debug!(why = %logsafe::kind(&err), "could not query room messages to mark as read");
            None
        }
    }
}

/// Ends the task of [`UnreadFlags`] when the last clone of them is dropped, also when a panic
/// passes through and nobody called [`UnreadFlags::stop`].
struct UnreadTaskGuard(rt::AbortHandle);

impl Drop for UnreadTaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Sets and takes back "marked as unread" (`m.marked_unread` in a room's account
/// data). One request after the other, in the order they were asked for: marking a
/// room and opening it right away must not reach the server the other way round.
///
/// What the SDK knows of the flag is what the last sync said, which lags behind
/// what was sent from here a moment ago. So what was last sent is remembered for a
/// while as a second witness, and a request is only skipped when nothing speaks
/// against the room being that way already.
#[derive(Clone)]
pub(super) struct UnreadFlags {
    queue: UnboundedSender<(Room, bool)>,
    /// The task that sends them; stopped with the session or when the last clone drops.
    task: Arc<UnreadTaskGuard>,
}

impl UnreadFlags {
    /// For this long what we sent is remembered next to what the last sync said.
    const TRUST_SENT: std::time::Duration = std::time::Duration::from_secs(30);

    /// Ends when the last copy of the handle is dropped, or at [`Self::stop`].
    pub(super) fn start(
        events: crate::matrix::MatrixEventTx,
        left: crate::matrix::left::LeftRooms,
    ) -> Self {
        Self::start_within(events, left, crate::matrix::requests::STEP)
    }

    /// [`Self::start`], where each request may take `budget` in all: a server that asks
    /// for minutes of patience holds up the marks behind it no longer than that.
    pub(super) fn start_within(
        events: crate::matrix::MatrixEventTx,
        left: crate::matrix::left::LeftRooms,
        budget: std::time::Duration,
    ) -> Self {
        use matrix_sdk::ruma::events::marked_unread::MarkedUnreadEventContent;
        let (queue, mut wanted) = tokio::sync::mpsc::unbounded_channel::<(Room, bool)>();
        let task = rt::spawn(async move {
            let mut sent: std::collections::HashMap<
                matrix_sdk::ruma::OwnedRoomId,
                (bool, crate::time::Instant),
            > = Default::default();
            let mut panics = 0usize;
            while let Some((room, unread)) = wanted.recv().await {
                let step = async {
                    if !is_joined(&room, &left) {
                        return;
                    }
                    sent.retain(|_, (_, at)| at.elapsed() < Self::TRUST_SENT);
                    let synced = room.is_marked_unread();
                    // Skipping is only to spare the server a request that changes
                    // nothing, so it needs both witnesses to agree: the last sync, and
                    // what was last sent from here if the sync may not have caught up
                    // with it. When they differ (our own request still on its way back,
                    // or another client changed the flag meanwhile) the request goes
                    // out: once too often does no harm, once too rarely leaves the room
                    // marked the wrong way.
                    let ours = sent.get(room.room_id()).map(|(ours, _)| *ours);
                    if !Self::needs_request(synced, ours, unread) {
                        return;
                    }
                    let request = room.set_account_data(MarkedUnreadEventContent::new(unread));
                    let failed = match rt::timeout(budget, request).await {
                        Ok(Ok(_)) => {
                            let at = crate::time::Instant::now();
                            sent.insert(room.room_id().to_owned(), (unread, at));
                            None
                        }
                        Ok(Err(err)) => {
                            tracing::warn!(why = %logsafe::kind(&err), "could not change the unread mark");
                            Some(explain(&err))
                        }
                        Err(_) => {
                            tracing::warn!(why = %logsafe::TIMED_OUT, "could not change the unread mark");
                            Some(crate::matrix::requests::TOO_SLOW.to_owned())
                        }
                    };
                    // Only the mark itself is worth a word: taking one back is a side
                    // effect of reading, which went fine.
                    if let Some(why) = failed.filter(|_| unread) {
                        let _ = events.send(MatrixEvent::ActionFailed(format!(
                            "Could not mark the room as unread: {why}"
                        )));
                    }
                };
                if crate::reply_guard::run_guarded_step("rooms::unread_flags", &mut panics, step)
                    .await
                    == crate::reply_guard::StepOutcome::Exhausted
                {
                    break;
                }
            }
        });
        Self {
            queue,
            task: Arc::new(UnreadTaskGuard(task.abort_handle())),
        }
    }

    pub(super) fn set(&self, room: Room, unread: bool) {
        let _ = self.queue.send((room, unread));
    }

    /// At the end of the session: the marks not sent yet are not sent any more.
    pub(super) fn stop(&self) {
        self.task.0.abort();
    }

    /// Whether asking for `wanted` changes anything, given what the last sync said
    /// and what was last sent from here (if that is recent).
    pub(super) fn needs_request(synced: bool, ours: Option<bool>, wanted: bool) -> bool {
        synced != wanted || ours.is_some_and(|ours| ours != wanted)
    }
}

#[cfg(test)]
mod tests;
