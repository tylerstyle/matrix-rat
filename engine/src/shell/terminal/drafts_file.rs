//! `pending-drafts.json` holds the drafts that the store could not take, as no worker ran. Here
//! it is read after a login, and changed or removed as the store takes them over: never on the
//! loop, and never for longer than a slow disk may hold the app up. What is in it is in
//! `app/drafts/file.rs`.

use std::time::Duration;

use anyhow::Result;

use super::programs::reap_shell_join_set;
use crate::app::App;
use crate::rt;

/// Bound for reading, writing, or sweeping `pending-drafts.json` off async threads so
/// a hung data directory never stalls startup, login, or quit.
pub(super) const PENDING_DRAFTS_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Removes an applied `pending-drafts.json` of `owner`, falling back to setting it aside
/// if unlink fails, and to emptying it where it is if that fails too, so the same file
/// cannot be re-merged on a subsequent run.
pub(super) fn remove_or_set_aside_pending_drafts_sync(path: &std::path::Path, owner: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(
                why = %crate::logsafe::kind(&err),
                "could not remove applied pending offline drafts file; setting aside"
            );
            if let Err(err) = crate::storage::set_aside_path(path, "flushed") {
                tracing::warn!(
                    why = %crate::logsafe::kind(&err),
                    "could not set aside applied pending offline drafts file; emptying it"
                );
                if let Err(err) = crate::app::empty_pending_drafts_in_place(path, owner) {
                    tracing::warn!(
                        why = %crate::logsafe::kind(&err),
                        "could not empty applied pending offline drafts file"
                    );
                }
            }
        }
    }
}

/// Applies the result of a bounded `load_pending_drafts_for_user` read to `app`.
pub(super) fn apply_loaded_pending_drafts(
    app: &mut App,
    user_id: &str,
    loaded: Result<crate::app::PendingDraftsLoad, ()>,
) {
    match loaded {
        Ok(crate::app::PendingDraftsLoad::Ready(drafts)) => {
            app.clear_pending_drafts_file_locked();
            app.restore_and_flush_pending_drafts(user_id, drafts);
        }
        Ok(crate::app::PendingDraftsLoad::Locked) => app.mark_pending_drafts_file_locked(),
        Ok(
            crate::app::PendingDraftsLoad::Missing
            | crate::app::PendingDraftsLoad::OtherOwner
            | crate::app::PendingDraftsLoad::DamagedSetAside,
        ) => app.no_pending_drafts_file(user_id),
        Err(()) => {
            tracing::warn!("timed out or failed reading pending offline drafts");
            // Prevent a later quit write from overwriting an unreadable/unread file.
            app.mark_pending_drafts_file_locked();
        }
    }
}

/// One bounded read of `pending-drafts.json` for `owner`, off the UI loop: `Err` when it
/// did not finish in time (a hung data folder).
async fn load_pending_drafts_bounded(
    path: &std::path::Path,
    owner: String,
) -> Result<crate::app::PendingDraftsLoad, ()> {
    let read_path = path.to_path_buf();
    rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            crate::app::load_pending_drafts_for_user(&read_path, &owner)
        }),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or(())
}

/// The files with drafts that an earlier run left beside `pending-drafts.json` for want of room in
/// it, of which the user is told now. Asked at the start only, and bounded as well: at a quit
/// nobody could read it.
async fn left_out_drafts_bounded(
    path: &std::path::Path,
    owner: String,
    loaded: &Result<crate::app::PendingDraftsLoad, ()>,
) -> Vec<String> {
    match loaded {
        Ok(
            crate::app::PendingDraftsLoad::Ready(_)
            | crate::app::PendingDraftsLoad::Missing
            | crate::app::PendingDraftsLoad::DamagedSetAside,
        ) => {}
        // They are those of another account, or the folder does not answer.
        Ok(crate::app::PendingDraftsLoad::OtherOwner | crate::app::PendingDraftsLoad::Locked)
        | Err(()) => return Vec::new(),
    }
    let path = path.to_path_buf();
    rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || crate::app::keep_left_out_drafts(&path, &owner)),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default()
}

/// What a read of `pending-drafts.json` sends back: the account it was read for,
/// what was found, and the files with drafts beside it ([`left_out_drafts_bounded`]).
type PendingDraftsLoaded = (
    String,
    Result<crate::app::PendingDraftsLoad, ()>,
    Vec<String>,
);

/// The terminal's `pending-drafts.json` work, all of it off the UI loop: the load once
/// an account is `LoggedIn`, what is left of it as the store takes its drafts, the removal
/// after a logout, and what is still due at quit. The loop and its tests use this one
/// path.
pub(super) struct PendingDraftsIo {
    path: std::path::PathBuf,
    back: tokio::sync::mpsc::UnboundedSender<PendingDraftsLoaded>,
    pub(super) loaded: tokio::sync::mpsc::UnboundedReceiver<PendingDraftsLoaded>,
    /// A load was started and has not come back.
    in_flight: bool,
    tasks: rt::JoinSet<()>,
    /// What changes the file, one after the other: a late write must not bring back what
    /// was removed since. Nor is it read meanwhile, as that may put another one in its place.
    pub(super) change: rt::JoinSet<()>,
}

impl PendingDraftsIo {
    pub(super) fn new(path: std::path::PathBuf) -> Self {
        let (back, loaded) = tokio::sync::mpsc::unbounded_channel();
        Self {
            path,
            back,
            loaded,
            in_flight: false,
            tasks: rt::JoinSet::new(),
            change: rt::JoinSet::new(),
        }
    }

    /// Starts what the app asked for since: the change of the file once the store holds
    /// drafts of it, or its removal after a logout, the load after a `LoggedIn` (one at a
    /// time).
    pub(super) fn start_requested(&mut self, app: &mut App) {
        self.change_file(app);
        if !self.in_flight
            && self.change.is_empty()
            && let Some(user_id) = app.take_pending_drafts_load_user()
        {
            self.in_flight = true;
            let read_path = self.path.clone();
            let back = self.back.clone();
            self.tasks.spawn(async move {
                let loaded = load_pending_drafts_bounded(&read_path, user_id.clone()).await;
                let left_out = left_out_drafts_bounded(&read_path, user_id.clone(), &loaded).await;
                let _ = back.send((user_id, loaded, left_out));
            });
        }
        reap_shell_join_set("shell::pending_drafts", &mut self.tasks);
    }

    /// A load came back: merged into the app, which hands its drafts to the worker.
    pub(super) fn on_loaded(
        &mut self,
        app: &mut App,
        (user_id, loaded, left_out): PendingDraftsLoaded,
    ) {
        self.in_flight = false;
        let damaged = matches!(loaded, Ok(crate::app::PendingDraftsLoad::DamagedSetAside));
        apply_loaded_pending_drafts(app, &user_id, loaded);
        app.tell_of_drafts_not_back(&user_id, damaged, &left_out);
    }

    /// Removes the file after a logout, or leaves in it what the store does not hold yet,
    /// once the change before is done, or the load.
    fn change_file(&mut self, app: &mut App) {
        reap_shell_join_set("shell::pending_drafts", &mut self.change);
        if self.in_flight || !self.change.is_empty() {
            return;
        }
        let path = self.path.clone();
        if app.take_pending_drafts_remove_request() {
            self.change
                .spawn(async move { remove_pending_drafts_bounded(&path).await });
        } else if let Some(left) = app.take_pending_drafts_left() {
            self.change.spawn(leave_pending_drafts_bounded(path, left));
        }
    }

    /// A change of the file has ended: the next can begin.
    async fn changed(&mut self) -> Option<()> {
        self.change.join_next().await.map(drop)
    }

    /// At quit, before the drafts are written: a load still on its way gets a moment;
    /// a file the quit would write over unread (that load's too, when it is late) is
    /// read now, bounded, its drafts kept below this run's, and one that cannot be read
    /// counts as locked, so the quit write never replaces unread drafts; a read that was
    /// started gets up to 500 ms to end.
    pub(super) async fn finish_at_quit(mut self, app: &mut App) {
        if self.in_flight
            && let Ok(Some(loaded)) =
                rt::timeout(Duration::from_millis(250), self.loaded.recv()).await
        {
            self.on_loaded(app, loaded);
        }
        // A change of the file under way ends first, or it could go over what the quit
        // writes: it takes no longer than its own bound. (What else is to be changed is part
        // of the quit's write, or done after it.)
        while self.changed().await.is_some() {}
        if let Some(owner) = app.pending_drafts_to_read_before_quit() {
            match load_pending_drafts_bounded(&self.path, owner.clone()).await {
                Ok(crate::app::PendingDraftsLoad::Ready(drafts)) => {
                    app.keep_unmerged_pending_drafts(&owner, drafts);
                }
                Ok(crate::app::PendingDraftsLoad::Locked) | Err(()) => {
                    app.mark_pending_drafts_file_locked();
                }
                // Nothing of this account's there (any more).
                Ok(
                    crate::app::PendingDraftsLoad::Missing
                    | crate::app::PendingDraftsLoad::OtherOwner
                    | crate::app::PendingDraftsLoad::DamagedSetAside,
                ) => {}
            }
        }
        let _ = rt::timeout(Duration::from_millis(500), async {
            while self.tasks.join_next().await.is_some() {}
        })
        .await;
    }
}

/// Writes `left` as `pending-drafts.json`, the drafts of it that the store does not hold yet,
/// or removes the file if there is none, within a bounded blocking step.
pub(super) async fn leave_pending_drafts_bounded(
    path: std::path::PathBuf,
    left: crate::app::PendingDraftsFile,
) {
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            // (Their file, though that of another account may have taken its place since.)
            let theirs = crate::app::bring_back_pending_drafts(&path, &left.owner);
            if !left.drafts.is_empty() {
                crate::app::write_pending_drafts(&path, &left);
            } else if theirs {
                remove_or_set_aside_pending_drafts_sync(&path, &left.owner);
            }
        }),
    )
    .await;
}

/// Removes `pending-drafts.json` and any set-aside or half-written sibling files within
/// a bounded blocking step (used on explicit logout).
pub(super) async fn remove_pending_drafts_bounded(path: &std::path::Path) {
    let sweep = path.to_path_buf();
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            crate::storage::remove_with_siblings(&sweep);
        }),
    )
    .await;
}

/// Writes any unsaved offline drafts at quit via `storage::write_whole` inside a bounded
/// blocking step so a stuck data directory cannot hang shutdown.
pub(super) async fn persist_pending_drafts_on_quit(app: &mut App, path: &std::path::Path) {
    let payload = app.take_unsaved_drafts_for_quit();
    let write_path = path.to_path_buf();
    let _ = rt::timeout(
        PENDING_DRAFTS_IO_TIMEOUT,
        tokio::task::spawn_blocking(move || {
            if let Some(payload) = payload {
                crate::app::write_pending_drafts(&write_path, &payload);
            }
            // Cut-off write halves go after this write, never during it: a write that
            // outlives the timeout keeps its half until it renames it.
            crate::storage::remove_written_halves(&write_path);
        }),
    )
    .await;
}

#[cfg(test)]
mod tests;
