//! Loading older messages as the user scrolls up: the page itself, whether there is anything
//! older still, and an answer that comes after the messages it speaks of ([`PageEffectFence`]).
//! Also what is answered for a page of newer messages, which there is in the view around a
//! message.
//!
//! A page in the background in general, whatever it is of, is in [`crate::matrix::paging`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Result;
use matrix_sdk_ui::eyeball_im::Vector;
use matrix_sdk_ui::timeline::{Timeline, TimelineItem};

use super::forward_changes::deliver_after_forward_flush;
use super::{PAGE, PAGE_BUDGET, Timelines, is_joined};
use crate::logsafe;
use crate::matrix::MatrixEvent;
use crate::matrix::paging::{self, PageError, Paging};

impl Timelines {
    /// Loads one page of older messages into `self.paginator` and reports completion for
    /// `generation`. Any matching `MatrixCmd::Paginate` until it answers is coalesced.
    pub(super) fn spawn_paginate(
        &mut self,
        timeline: Arc<Timeline>,
        detached_start: Option<Arc<AtomicBool>>,
        generation: u64,
    ) {
        let live = detached_start.is_none() && !timeline.is_threaded();
        let left = self.left.clone();
        let events = self.events.clone();
        let ctl = self.forward_ctl.clone();
        let paging = Paging::spawn_with(
            (page_failed(generation), None),
            async move {
                let timeline_for_capture = Arc::clone(&timeline);
                let timeline_for_page = Arc::clone(&timeline);
                let left_for_page = left.clone();
                paginate_back_with_fence(
                    live,
                    || is_joined(timeline.room(), &left),
                    move || async move {
                        let items = timeline_for_capture.items().await;
                        first_event_id(&items)
                    },
                    move || async move {
                        paging::within(
                            PAGE_BUDGET,
                            page_back(&timeline_for_page, live, &left_for_page),
                        )
                        .await
                    },
                    detached_start,
                    generation,
                )
                .await
            },
            move |(answer, wait_for_diff)| {
                deliver_after_forward_flush(&ctl, &events, answer, wait_for_diff);
            },
        );
        // One of an older generation would never answer this one: nobody waits for it.
        if let Some((_, older)) = self.paginator.replace((generation, paging)) {
            older.task.abort();
        }
    }
}

/// Whether an opened thread timeline needs its first backwards page loaded: the SDK's
/// `ThreadEventCache` starts empty (or with only live replies synced since it was made)
/// until a backwards page loads `/relations` and the root event.
pub(super) fn thread_needs_page(items: &Vector<Arc<TimelineItem>>, root: &str) -> bool {
    thread_page_needed(
        items.iter().filter_map(|item| {
            item.as_event()
                .map(|event| event.event_id().map(|id| id.as_str()))
        }),
        root,
        usize::from(PAGE),
    )
}

pub(super) fn thread_page_needed<'a>(
    event_ids: impl IntoIterator<Item = Option<&'a str>>,
    root: &str,
    page: usize,
) -> bool {
    let mut events = 0usize;
    for id in event_ids {
        if id == Some(root) {
            return false;
        }
        events += 1;
        if events >= page {
            return false;
        }
    }
    true
}

/// Whether the oldest message of a live timeline (`thread`: of that thread) is loaded.
pub(super) fn start_loaded(items: &Vector<Arc<TimelineItem>>, thread: Option<&str>) -> bool {
    match thread {
        // A thread's timeline has no start marker. Its first message is the last thing
        // loaded, when there is nothing older left.
        Some(root) => items
            .iter()
            .filter_map(|item| item.as_event()?.event_id())
            .any(|id| id == root),
        None => items.iter().any(|item| item.is_timeline_start()),
    }
}

/// Loads a page of older messages of `timeline`, a live one if `live`: whether the start
/// was reached.
///
/// A live timeline shows only the last 20 items of what comes into it while it is empty
/// (after a clear, or while its first page waits for the server), and a page that ends at
/// the start shows no more of them (matrix-sdk-ui 0.21.0; its skip count is for live
/// timelines only). Asked once more, one that still hides some shows the next of them and
/// says it is not at the start, so the UI pages on; one that hides none says the start
/// again, from what the event cache knows, without asking the server. A page of one that
/// was empty is asked once more after an error too: what came in meanwhile may be hidden
/// the same way, and the UI, told the start for the error, would not ask for it.
///
/// Stops at once (reporting the start) if the account is no longer joined to the room:
/// paginating a left or forgotten room gets 403 Forbidden from servers such as Tuwunel.
pub(super) async fn page_back(
    timeline: &Timeline,
    live: bool,
    left: &crate::matrix::left::LeftRooms,
) -> Result<bool, PageError> {
    if !is_joined(timeline.room(), left) {
        return Ok(true);
    }
    let was_empty = live && timeline.items().await.is_empty();
    let answer = match paging::backwards(timeline, PAGE).await {
        Err(err) if was_empty => {
            if !is_joined(timeline.room(), left) {
                return Ok(true);
            }
            tracing::debug!(why = %logsafe::kind(&err), "the first page failed, asked once more");
            paging::backwards(timeline, PAGE).await
        }
        answer => answer,
    };
    // The start, said of a live timeline, is asked once more, also after a retry: what
    // came in meanwhile can still be hidden.
    match answer {
        Ok(true) if live => {
            if !is_joined(timeline.room(), left) {
                return Ok(true);
            }
            paging::backwards(timeline, PAGE).await
        }
        answer => answer,
    }
}

/// What the UI is told of a page of newer messages of a detached slice, and what the
/// slice's end flag becomes (`None`: as it was). A failure is not the end: it used to be,
/// and the slice then stayed short of the newer messages until it was opened again.
pub(super) fn forward_answer(
    generation: u64,
    page: Result<bool, PageError>,
) -> (MatrixEvent, Option<bool>) {
    match page {
        Ok(reached_end) => (
            MatrixEvent::PaginatedForwards {
                generation,
                reached_end,
            },
            Some(reached_end),
        ),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load newer messages");
            (
                MatrixEvent::PaginateFailed {
                    generation,
                    newer: true,
                },
                None,
            )
        }
    }
}

/// Identifies the earliest real timeline event visible before a live back-page started,
/// so [`forward`](super::forward_changes::forward) can tell when that page's own events have
/// actually reached the timeline stream (rather than releasing `Paginated` on an unrelated
/// `PushBack`, receipt, or virtual `TimelineStart` item).
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PageEffectFence {
    pub(super) before_first_event: Option<String>,
}

/// Hand-written: never print event or transaction IDs in logs/`Debug`.
impl std::fmt::Debug for PageEffectFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageEffectFence")
            .field("has_before", &self.before_first_event.is_some())
            .finish()
    }
}

/// Returns a stable identifier for the earliest real event item in `items`, skipping
/// virtual items such as `TimelineStart` or date dividers. Prefers `transaction_id()`
/// when present so an unsent local echo's server ack does not change the identifier and
/// prematurely release a deferred pagination fence.
pub(super) fn first_event_id(items: &Vector<Arc<TimelineItem>>) -> Option<String> {
    items.iter().find_map(|item| {
        let ev = item.as_event()?;
        ev.transaction_id()
            .map(|id| format!("txn:{id}"))
            .or_else(|| ev.event_id().map(ToString::to_string))
    })
}

/// The page of older messages for `generation` was not loaded, and may be asked for again.
pub(super) fn page_failed(generation: u64) -> MatrixEvent {
    MatrixEvent::PaginateFailed {
        generation,
        newer: false,
    }
}

/// Runs one back-page step for `generation`, capturing the first real event item BEFORE
/// paging so a joined live timeline can fence `Paginated` on that page's own diff effect.
pub(super) async fn paginate_back_with_fence<F, Fut, G, Gut>(
    live: bool,
    joined_after: impl Fn() -> bool,
    capture_first_event: G,
    run_page_back: F,
    detached_start: Option<Arc<AtomicBool>>,
    generation: u64,
) -> (MatrixEvent, Option<PageEffectFence>)
where
    G: FnOnce() -> Gut,
    Gut: std::future::Future<Output = Option<String>>,
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<bool, PageError>>,
{
    let before_first_event = if live {
        capture_first_event().await
    } else {
        None
    };
    match run_page_back().await {
        Ok(reached_start) => {
            if let Some(flag) = detached_start {
                flag.store(reached_start, Ordering::Release);
            }
            (
                MatrixEvent::Paginated {
                    generation,
                    reached_start,
                },
                (live && joined_after()).then_some(PageEffectFence { before_first_event }),
            )
        }
        // All caches were cleared after a panic: the timeline starts afresh, and
        // its reset reaches the UI on its own, perhaps before this answer, which
        // must not then say the start of what is loaded anew was reached.
        Err(PageError::Panicked { cleared: true }) => (
            MatrixEvent::Paginated {
                generation,
                reached_start: false,
            },
            None,
        ),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not load older messages");
            (page_failed(generation), None)
        }
    }
}

#[cfg(test)]
mod tests;
