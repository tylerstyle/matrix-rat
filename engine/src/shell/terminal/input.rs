//! The keys, clicks and pastes that the terminal sends: read as they come, a whole burst in one
//! turn of the loop, and given to the app until it wants something of the shell first.
//!
//! The stream they come from is private to this module, so that the loop cannot read it in
//! another way.

use std::collections::VecDeque;
use std::io;
use std::task::Poll;

use crossterm::event::{
    Event as CrosstermEvent, EventStream, MouseEventKind as CrosstermMouseEventKind,
};
use futures::StreamExt;

use crate::app::App;

/// Maximum queued input events drained per loop turn before drawing.
pub(super) const DRAIN_MAX_INPUT: usize = 64;

/// Collapses consecutive `Resize` events and consecutive same-button `Drag` events while
/// preserving every key, paste, scroll, click, and focus event in order.
pub(super) fn coalesce_terminal_events(events: Vec<CrosstermEvent>) -> Vec<CrosstermEvent> {
    let mut out: Vec<CrosstermEvent> = Vec::with_capacity(events.len());
    for event in events {
        match (&event, out.last_mut()) {
            (CrosstermEvent::Resize(..), Some(last @ CrosstermEvent::Resize(..))) => {
                *last = event;
            }
            (CrosstermEvent::Mouse(cur), Some(CrosstermEvent::Mouse(prev)))
                if matches!(cur.kind, CrosstermMouseEventKind::Drag(_))
                    && cur.kind == prev.kind =>
            {
                *prev = *cur;
            }
            _ => out.push(event),
        }
    }
    out
}

/// Applies coalesced terminal input events from `batch` to `app`, stopping early
/// whenever `app` needs a shell-loop turn before more input.
///
/// - On quit or an external editor request (`Action::ComposeInEditor`), remaining
///   events in the batch are dropped so keys typed ahead for `$EDITOR` never land in
///   the composer or send a draft prematurely.
/// - On other single-slot shell hand-offs (suspend, paste, playback, recording,
///   catch-up summary, clipboard copy), remaining events stay in `pending` so the next
///   loop turn serves the hand-off first and then applies them in order.
pub(super) fn apply_input_batch(
    batch: Vec<CrosstermEvent>,
    pending: &mut VecDeque<CrosstermEvent>,
    app: &mut App,
) {
    pending.extend(coalesce_terminal_events(batch));
    apply_input_queue(pending, app);
}

pub(super) fn apply_input_queue(pending: &mut VecDeque<CrosstermEvent>, app: &mut App) {
    while let Some(event) = pending.pop_front() {
        app.on_event(event.into());
        if app.should_quit() || app.editor_requested() {
            pending.clear();
            break;
        }
        if app.wants_shell_turn() {
            break;
        }
    }
}

/// What one turn of the loop read from the terminal: the events that were there, in
/// order, and whether the input ended after them. No `Debug`: the events are what was
/// typed, and the error is the system's text.
#[derive(Default)]
pub(super) struct InputBatch {
    pub(super) events: Vec<CrosstermEvent>,
    pub(super) end: Option<InputEnd>,
}

pub(super) enum InputEnd {
    Closed,
    Failed(io::Error),
}

/// Waits for the terminal's next input event and takes every one already behind it (up
/// to [`DRAIN_MAX_INPUT`]) in the same poll, so a burst is handled in one frame.
///
/// Every poll of `events` here is made with the waker of the task that awaits this
/// future, also the one that finds nothing more: crossterm's `EventStream` keeps the
/// waker of the first poll that found nothing and wakes only that one when the next key
/// comes, ignoring the wakers of later polls until then. A poll with a waker of no task
/// (`now_or_never`) left nobody to wake, and every key after it waited for the loop's
/// next tick, up to 250 ms (1.7.0).
pub(super) fn next_input_batch<S>(events: &mut S) -> impl Future<Output = InputBatch> + '_
where
    S: futures::Stream<Item = io::Result<CrosstermEvent>> + Unpin,
{
    std::future::poll_fn(move |cx| {
        let mut batch = InputBatch::default();
        while batch.events.len() < DRAIN_MAX_INPUT {
            match events.poll_next_unpin(cx) {
                Poll::Ready(Some(Ok(event))) => batch.events.push(event),
                Poll::Ready(Some(Err(err))) => {
                    batch.end = Some(InputEnd::Failed(err));
                    break;
                }
                Poll::Ready(None) => {
                    batch.end = Some(InputEnd::Closed);
                    break;
                }
                Poll::Pending if batch.events.is_empty() => return Poll::Pending,
                Poll::Pending => break,
            }
        }
        Poll::Ready(batch)
    })
}

/// crossterm's input stream behind the one way the loop may read it,
/// [`next_input_batch`] on the loop's own waker. Its field is private to this module:
/// polling the stream with a borrowed waker (`now_or_never`, as 1.7.0 did) does not
/// compile outside it.
pub(super) struct TerminalInput(EventStream);

impl TerminalInput {
    /// Starts crossterm's reader of the terminal (on its first poll).
    pub(super) fn new() -> Self {
        Self(EventStream::new())
    }

    /// The next batch of input; see [`next_input_batch`].
    pub(super) fn next_batch(&mut self) -> impl Future<Output = InputBatch> + '_ {
        next_input_batch(&mut self.0)
    }
}

#[cfg(test)]
mod tests;
