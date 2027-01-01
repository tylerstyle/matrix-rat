//! The app ends, or its loop panicked: the drafts are saved, what was just sent gets a moment
//! to reach the send queue, and the worker closes its stores. Each step has a time limit.

use std::time::Duration;

use futures::FutureExt;

use super::drafts_file::{
    PendingDraftsIo, leave_pending_drafts_bounded, persist_pending_drafts_on_quit,
    remove_pending_drafts_bounded,
};
use super::external_editor;
use super::worker::WorkerLoopState;
use crate::app::App;
use crate::matrix::{self, MatrixEvent};
use crate::rt;

/// At quit, how long the worker's answer to a message sent a moment ago is waited for
/// (it normally takes a few milliseconds: the message is written to the send queue).
const TEXT_ANSWER_WAIT: Duration = Duration::from_secs(2);

/// After a panic of the interface, how long the worker is given to store the draft
/// before the app ends.
pub(super) const PANIC_SAVE_WAIT: Duration = Duration::from_secs(2);

/// The quit's last steps for the drafts and the worker, in this order: a worker that
/// crashed without its crash being told yet is taken as down; what is still due for
/// `pending-drafts.json` is read; the drafts are written and the worker stopped, both
/// bounded.
pub(super) async fn finish_drafts_and_worker_at_quit(
    app: &mut App,
    mut worker: WorkerLoopState,
    drafts_io: PendingDraftsIo,
    pending_drafts_path: &std::path::Path,
    demo: bool,
) {
    worker.take_gone_worker_at_quit(app);
    // What is still due for `pending-drafts.json` before the drafts are written: a load
    // on its way, a file the write would replace unread, removals that were started.
    if !demo {
        drafts_io.finish_at_quit(app).await;
    } else {
        drop(drafts_io);
    }
    // Let the worker finish handing any queued files to the send queue, or saving a
    // login (`matrix::saving`), and stop syncing cleanly, while `app` stays alive so
    // temporary voice and picture files stay on disk until the worker has read them. Also
    // wait (bounded) for any dying crashed `Client` slot so `runtime.shutdown_timeout`
    // never cuts a SQLite store write mid-flight.
    let wait = if app.sends_out() || app.login_open() {
        Duration::from_secs(7)
    } else {
        Duration::from_secs(3)
    };
    finish_worker_shutdown(app, worker, pending_drafts_path, demo, wait).await;
}

/// Persists any unsaved offline drafts, shuts down the active worker, drains any final
/// `LoggedOut` event, and awaits the active or previously dying `Client` slot drop within
/// `wait` so runtime shutdown does not cut a store write mid-flight.
pub(super) async fn finish_worker_shutdown(
    app: &mut App,
    mut worker: WorkerLoopState,
    pending_drafts_path: &std::path::Path,
    demo: bool,
    wait: Duration,
) {
    if !demo {
        if app.take_pending_drafts_remove_request() {
            remove_pending_drafts_bounded(pending_drafts_path).await;
        }
        persist_pending_drafts_on_quit(app, pending_drafts_path).await;
    }
    let mut final_slot = worker.dying_client.take();
    if let (Some(matrix), Some(mut events)) = (worker.matrix.take(), worker.events.take()) {
        let live_slot = matrix.client_slot();
        if final_slot.as_ref().is_none_or(|slot| !slot.is_alive()) {
            final_slot = Some(live_slot);
        }
        wait_for_text_answers(app, &mut worker.held, &mut events, TEXT_ANSWER_WAIT).await;
        // The worker takes commands in order: the draft is written before it stops.
        app.shut_down_worker();
        // Close every command sender so the worker also sees the channel end.
        drop(matrix);
        let _ = rt::timeout(wait, drain_at_close(app, &mut worker.held, &mut events)).await;
        if !demo && app.take_pending_drafts_remove_request() {
            remove_pending_drafts_bounded(pending_drafts_path).await;
        }
    }
    // Drafts of the file were stored, just now or before; or some were refused just now.
    if !demo && let Some(left) = app.take_pending_drafts_at_close() {
        leave_pending_drafts_bounded(pending_drafts_path.to_path_buf(), left).await;
    }
    if let Some(slot) = final_slot
        && slot.is_alive()
    {
        let _ = slot.wait_until_dropped(wait).await;
    }
}

/// Shuts down an already-spawned Matrix worker if terminal/signal initialization fails
/// before the main loop starts, so the worker is never dropped mid-store-write.
pub(super) async fn stop_worker_early(
    matrix: Option<matrix::MatrixHandle>,
    matrix_events: Option<crate::matrix::MatrixEventRx>,
) {
    if let Some(matrix) = matrix {
        matrix.shut_down();
        let _ = rt::timeout(Duration::from_secs(3), matrix.stopped()).await;
    }
    drop(matrix_events);
}

/// Runs the interface's loop, catching a panic in it for [`save_draft_after_panic`].
pub(super) async fn catching_panic<T>(app_loop: impl Future<Output = T>) -> std::thread::Result<T> {
    std::panic::AssertUnwindSafe(app_loop).catch_unwind().await
}

/// The interface's loop panicked: the hook has handed the terminal back and printed the
/// panic. What was being written goes to the worker, which still runs, and the worker
/// is given up to `wait` to store it before the app ends (a draft is otherwise saved
/// only a moment after it was typed).
pub(super) async fn save_draft_after_panic(
    app: &mut App,
    matrix: Option<&matrix::MatrixHandle>,
    wait: Duration,
) {
    app.shut_down_worker();
    if let Some(matrix) = matrix {
        let _ = rt::timeout(wait, matrix.stopped()).await;
    }
}

/// At quit: a message sent a moment ago is still the stored draft until the worker says
/// the send queue holds it. Its answer is waited for, up to `wait`, so that the draft is
/// removed if it went (it would come back at the next start), and written again with
/// the text if it did not. What the worker said already and was held (while the
/// external editor had the terminal, or past a batch's budget) comes first: the answer
/// may be among it.
pub(super) async fn wait_for_text_answers(
    app: &mut App,
    held: &mut external_editor::HeldEvents,
    events: &mut crate::matrix::MatrixEventRx,
    wait: Duration,
) {
    let answered = async {
        while app.texts_out() {
            match external_editor::next_matrix_event(held, Some(&mut *events)).await {
                Some(event) => app.on_matrix(event),
                None => break,
            }
        }
    };
    let _ = rt::timeout(wait, answered).await;
}

/// Once the worker was told to stop: what it says until it has, held events first. A
/// logout that ends while the app closes still takes along what the account kept here, and
/// what is stored meanwhile leaves the drafts file, or comes into it if it is refused.
pub(super) async fn drain_at_close(
    app: &mut App,
    held: &mut external_editor::HeldEvents,
    events: &mut crate::matrix::MatrixEventRx,
) {
    while let Some(event) = external_editor::next_matrix_event(held, Some(&mut *events)).await {
        if matches!(
            event,
            MatrixEvent::LoggedOut
                | MatrixEvent::DraftSaved { .. }
                | MatrixEvent::DraftNotSaved { .. }
                | MatrixEvent::DraftsKept { .. }
        ) {
            app.on_matrix(event);
        }
    }
}

#[cfg(test)]
mod tests;
