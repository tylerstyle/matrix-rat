//! The timeline a command works on: one that is kept, or a new one. The SDK takes a moment to
//! build a timeline, so that is done beside the worker's loop, once for each room or thread; what
//! needs the timeline meanwhile is parked, and starts when it is there or hears why it cannot be
//! had.
//!
//! Opening a room, and which timelines are kept and for how long, is in [`super`].

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::{Result, anyhow};
use matrix_sdk::{Room, SendOutsideWasm};
use matrix_sdk_ui::timeline::{RoomExt, Timeline, TimelineFocus, TimelineReadReceiptTracking};

use super::{
    ActiveStream, OpenedTimeline, Parked, PendingBuild, PendingTimelineWork, StreamKind, Timelines,
};
use crate::logsafe;
use crate::matrix::answer::answer;
use crate::matrix::direct::Door;
use crate::matrix::reason::explain_any;
use crate::matrix::{SdkResult, threads};
use crate::rt::{self, JoinHandle};

pub(super) const NOT_OPENED: &str = "could not open the room's messages";

impl Timelines {
    pub(super) fn spawn_standalone_build(
        &self,
        room: Room,
        room_id: String,
        thread: Option<String>,
        key: String,
    ) -> JoinHandle<()> {
        let (door, late_members) = (self.door.clone(), self.late_members.clone());
        let of_thread = thread.clone();
        rt::spawn(answer(
            "rooms::standalone_build",
            self.open_tx.clone(),
            move |built| match built {
                Ok(timeline) => OpenedTimeline::Cached {
                    room_id,
                    thread,
                    timeline,
                },
                Err(error) => OpenedTimeline::CachedFailed { key, error },
            },
            Err(anyhow!("timeline setup stopped unexpectedly")),
            async move { build_timeline(&door, &room, of_thread.as_deref(), &late_members).await },
        ))
    }

    pub(super) fn run_pending_actions(&mut self, key: &str, timeline: Arc<Timeline>) {
        let Some(mut build) = self.pending_builds.remove(key) else {
            return;
        };
        if let Some(task) = build.standalone_task.take() {
            task.abort();
        }
        for parked in build.actions {
            match parked {
                Parked::Action { what, work } => self.spawn(what, work(timeline.clone())),
                Parked::Piece(waits) => {
                    let _ = waits.send(Ok(timeline.clone()));
                }
            }
        }
    }
}

impl Timelines {
    pub(super) async fn timeline(&mut self, room_id: &str) -> Result<Arc<Timeline>> {
        let key = threads::key(room_id, self.thread.as_deref());
        if let Some(timeline) = self.cached(&key) {
            return Ok(timeline);
        }
        let room = self.room(room_id)?;
        let thread = self.thread.clone();
        // The worker's loop waits here, and is needed while the write fence is up. (On the heap, as
        // the build itself is.)
        let builds = || {
            let (door, thread) = (&self.door, thread.as_deref());
            Box::pin(build_timeline(door, &room, thread, &self.late_members))
        };
        let timeline = self.door.unless_fenced(builds).await;
        let timeline = timeline.map_err(|blocked| anyhow!("{NOT_OPENED}: {blocked}"))??;
        self.cache_timeline(&room, room_id, thread.as_deref(), timeline.clone());
        Ok(timeline)
    }

    /// The timeline cannot be had that something waits for: a toast says why, or, if it is in a
    /// lane, its own answer.
    pub(super) fn fail_parked(&self, parked: Parked, err: anyhow::Error) {
        match parked {
            Parked::Action { what, .. } => self.fail(what, err),
            Parked::Piece(waits) => {
                tracing::warn!(why = %logsafe::kind_any(&err), "no timeline to send in");
                let _ = waits.send(Err(explain_any(&err)));
            }
        }
    }

    /// Looks up the room's live timeline (parking behind any in-flight build for the same
    /// view or spawning one shared off-loop build on cache miss so SQLite contention never
    /// blocks the worker loop).
    pub(super) async fn with_timeline<F, Fut>(&mut self, room_id: &str, what: &'static str, work: F)
    where
        F: FnOnce(Arc<Timeline>) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        let key = threads::key(room_id, self.thread.as_deref());
        if let Some(timeline) = self.cached(&key) {
            self.spawn(what, work(timeline));
            return;
        }
        let work: PendingTimelineWork = Box::new(move |timeline| Box::pin(work(timeline)));
        self.park(room_id, key, Parked::Action { what, work });
    }

    /// Has `parked` wait for the timeline `key` (see `threads::key`) of the room `room_id`, which
    /// is not at hand: for the build under way, or for one that starts now.
    pub(super) fn park(&mut self, room_id: &str, key: String, parked: Parked) {
        let opening_live = self.pending_open_room.as_ref().is_some_and(|pending| {
            threads::key(&pending.room_id, pending.thread.as_deref()) == key
        });
        if opening_live {
            self.pending_builds
                .entry(key)
                .or_default()
                .actions
                .push_back(parked);
            return;
        }
        if let Some(existing) = self.pending_builds.get_mut(&key) {
            existing.actions.push_back(parked);
            return;
        }
        let room = match self.room(room_id) {
            Ok(room) => room,
            Err(err) => return self.fail_parked(parked, err),
        };
        let task =
            self.spawn_standalone_build(room, room_id.to_owned(), self.thread.clone(), key.clone());
        self.pending_builds.insert(
            key,
            PendingBuild {
                actions: VecDeque::from([parked]),
                standalone_task: Some(task),
            },
        );
    }

    /// Returns the detached timeline when viewing it for `(room_id, self.thread)`,
    /// otherwise the live timeline, plus its `reached_start` flag if detached.
    pub(super) async fn active_timeline(
        &mut self,
        room_id: &str,
    ) -> Result<(Arc<Timeline>, Option<Arc<AtomicBool>>)> {
        if let Some(ActiveStream {
            room_id: active_room,
            thread,
            kind:
                StreamKind::Detached {
                    timeline,
                    reached_start,
                    ..
                },
            ..
        }) = &self.active
            && active_room == room_id
            && *thread == self.thread
        {
            return Ok((timeline.clone(), Some(reached_start.clone())));
        }
        Ok((self.timeline(room_id).await?, None))
    }

    /// The timeline of an older part of the room `room_id` (or of the thread a command is being
    /// handled for), if the user is looking at one.
    pub(super) fn shown_detached(&self, room_id: &str) -> Option<Arc<Timeline>> {
        if let Some(ActiveStream {
            room_id: active_room,
            thread,
            kind: StreamKind::Detached { timeline, .. },
            ..
        }) = &self.active
            && active_room == room_id
            && *thread == self.thread
        {
            return Some(timeline.clone());
        }
        None
    }

    /// Runs `work` against whichever timeline (detached or live) the user currently has
    /// open for `(room_id, self.thread)`, building off-loop on cache miss (`A4-8`).
    pub(super) async fn with_active_timeline<F, Fut>(
        &mut self,
        room_id: &str,
        what: &'static str,
        work: F,
    ) where
        F: FnOnce(Arc<Timeline>) -> Fut + SendOutsideWasm + 'static,
        Fut: Future<Output = Result<()>> + SendOutsideWasm + 'static,
    {
        if let Some(timeline) = self.shown_detached(room_id) {
            self.spawn(what, work(timeline));
            return;
        }
        self.with_timeline(room_id, what, work).await;
    }
}

/// Builds either a room's live timeline or a thread's timeline off the worker loop.
///
/// The room's list of members is looked at beside it: what is asked for the room next knows
/// whether that is whole, and the first message need not wait for it.
pub(super) async fn build_timeline(
    door: &Door,
    room: &Room,
    thread: Option<&str>,
    late_members: &crate::matrix::late_members::LateMembers,
) -> Result<Arc<Timeline>> {
    // (On the heap, as the build itself is: see `Door::open_timeline`.)
    let compared = Box::pin(late_members.compare(room));
    let build = async {
        match thread {
            Some(root) => threads::open(door, room, root).await,
            None => room_timeline(door, room).await,
        }
    };
    let ((), timeline) = tokio::join!(compared, build);
    // (The SDK asks whether the room is encrypted as it builds, if nobody has said so yet.)
    late_members.see_to_if_encrypted(room).await;
    let timeline = timeline?;
    #[cfg_attr(
        target_family = "wasm",
        expect(
            clippy::arc_with_non_send_sync,
            reason = "the browser runs on one thread; the SDK's timeline holds JS handles that are not Send, while natively the Arc is shared between tasks"
        )
    )]
    Ok(Arc::new(timeline))
}

/// The timeline of a room as the app shows it.
pub(super) async fn room_timeline(door: &Door, room: &Room) -> Result<Timeline> {
    let builder = || {
        room.timeline_builder()
            .with_internal_id_prefix(crate::matrix::next_timeline_prefix())
            .with_focus(TimelineFocus::Live {
                // Replies in a thread are shown in the thread (see `threads`).
                hide_threaded_events: true,
            })
            .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
    };
    let opened = door.open_timeline(builder).await;
    opened.sdk_context(NOT_OPENED)
}

#[cfg(test)]
mod tests;
