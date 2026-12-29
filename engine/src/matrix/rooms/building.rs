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
use tokio::sync::mpsc::UnboundedSender;

use super::{
    ActiveStream, OpenedTimeline, Parked, PendingBuild, PendingTimelineWork, StreamKind, Timelines,
};
use crate::logsafe;
use crate::matrix::{SdkResult, threads};
use crate::rt::{self, JoinHandle};

impl Timelines {
    pub(super) fn spawn_standalone_build(
        &self,
        room: Room,
        room_id: String,
        thread: Option<String>,
        key: String,
    ) -> JoinHandle<()> {
        let open_tx = self.open_tx.clone();
        let late_members = self.late_members.clone();
        rt::spawn(run_guarded_standalone_build(
            open_tx,
            key,
            move |open_tx, key| async move {
                match build_timeline(&room, thread.as_deref(), &late_members).await {
                    Ok(timeline) => {
                        let _ = open_tx.send(OpenedTimeline::Cached {
                            room_id,
                            thread,
                            timeline,
                        });
                    }
                    Err(error) => {
                        let _ = open_tx.send(OpenedTimeline::CachedFailed { key, error });
                    }
                }
            },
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
        let timeline = build_timeline(&room, thread.as_deref(), &self.late_members).await?;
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
                let _ = waits.send(Err(format!("{err:#}")));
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
    room: &Room,
    thread: Option<&str>,
    late_members: &crate::matrix::late_members::LateMembers,
) -> Result<Arc<Timeline>> {
    // (On the heap, as the build itself is: see `room_timeline`.)
    let compared = Box::pin(late_members.compare(room));
    let build = async {
        match thread {
            Some(root) => threads::open(room, root).await,
            None => room_timeline(room).await,
        }
    };
    let ((), timeline) = tokio::join!(compared, build);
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
pub(super) async fn room_timeline(room: &Room) -> Result<Timeline> {
    let build = room
        .timeline_builder()
        .with_internal_id_prefix(crate::matrix::next_timeline_prefix())
        .with_focus(TimelineFocus::Live {
            // Replies in a thread are shown in the thread (see `threads`).
            hide_threaded_events: true,
        })
        .track_read_marker_and_receipts(TimelineReadReceiptTracking::MessageLikeEvents)
        .build();
    // On the heap: the SDK's build is a future of some 13 KB, which every command that
    // waits for a timeline would carry otherwise, in its own future and, in a build
    // without optimisation, again on the stack for each place in `Timelines::handle`
    // that waits (see `the_futures_of_handling_a_command_stay_small`).
    Box::pin(build)
        .await
        .sdk_context("could not open the room's messages")
}

/// Panic-guarded wrapper for `spawn_standalone_build`.
pub(super) async fn run_guarded_standalone_build<F, Fut>(
    open_tx: UnboundedSender<OpenedTimeline>,
    key: String,
    work: F,
) where
    F: FnOnce(UnboundedSender<OpenedTimeline>, String) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let tx_fail = open_tx.clone();
    let key_fail = key.clone();
    crate::reply_guard::run_or_reply_on_panic(
        "rooms::standalone_build",
        work(open_tx, key),
        move || {
            let _ = tx_fail.send(OpenedTimeline::CachedFailed {
                key: key_fail,
                error: anyhow!("timeline setup stopped unexpectedly"),
            });
        },
    )
    .await;
}

#[cfg(test)]
mod tests;
