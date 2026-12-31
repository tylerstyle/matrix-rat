//! The slots of the worker's reads. Each read holds one for as long as its thread runs, even when
//! nobody waits for it any more, so that there are never more threads than slots. A read that finds
//! none free is refused, or waits in a line ([`WhenFull`]).
//!
//! A read may also have to wait although a slot is free: when another one that was given up on is
//! in its way ([`WorkerFsState::in_the_way`]). The user may take a file out of a message while it
//! is read, and send the next one, or the same again, at once.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::watch;

use super::MAX_IN_LINE;
use super::limits::UserPathError;
use super::links::LinkAliases;
use super::mounts::{MountEntry, normalize_lexical, resolve_mount_key};
use super::runner::WorkerFsRunner;
use crate::locks::lock_or_recover;
use crate::time::Instant;

/// How long a read waits behind reads given up on: for a slot while they hold all of them, or for
/// one that is in its way. Such a read ends at its next chunk, if its disk still answers; else it
/// goes on until the app ends. (One that has read its file and works on it needs no disk: it is
/// waited for as long as that work may take.)
pub(super) const GIVEN_UP_WAIT: Duration = Duration::from_secs(5);

pub(super) struct WorkerActiveEntry {
    pub(super) key: PathBuf,
    /// The path asked for, as typed (lexically normalised): a retry of the same file is
    /// refused while an earlier read of it that was given up on is still stuck.
    path: PathBuf,
    open_deadline: Instant,
    pub(super) opened: bool,
    pub(super) hung: bool,
    /// Set once the waiter gave up on this read; the reader stops at its next step.
    cancel: Arc<AtomicBool>,
    /// It has read its file and works on that, until then at the longest.
    pub(super) works_until: Option<Instant>,
}

impl WorkerActiveEntry {
    fn is_hung(&self, now: Instant) -> bool {
        self.hung || (!self.opened && now >= self.open_deadline)
    }

    pub(super) fn is_given_up(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// It ends before long, whatever its disk does: somebody waits for it and has bounds for it,
    /// or it needs the disk no more.
    fn will_end(&self, now: Instant) -> bool {
        !self.is_given_up() || self.works_until.is_some_and(|until| now < until)
    }

    /// When more is known of it than now, if it says nothing until then: whether its disk answers,
    /// or that its work takes longer than it may.
    fn is_clear_at(&self) -> Option<Instant> {
        if self.opened {
            self.works_until
        } else {
            Some(self.open_deadline)
        }
    }
}

/// What a read does that finds every slot taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WhenFull {
    /// It is refused ([`UserPathError::Busy`]).
    Refuse,
    /// It waits for its turn.
    Wait,
}

#[derive(Default)]
pub(super) struct WorkerFsState {
    pub(super) in_flight: usize,
    next_token: u64,
    /// The reads waiting for a slot, by their numbers, the first in front.
    pub(super) line: VecDeque<u64>,
    next_in_line: u64,
    /// Told at every change of the slots and of the line, under the lock.
    changes: watch::Sender<()>,
    pub(super) mounts: Vec<MountEntry>,
    pub(super) aliases: LinkAliases,
    pub(super) active: HashMap<u64, WorkerActiveEntry>,
    #[cfg(test)]
    pub(super) spawned_threads: usize,
    /// Mount table the threads use instead of `/proc/self/mountinfo`.
    #[cfg(test)]
    pub(super) mounts_override: Option<Vec<MountEntry>>,
    /// Holds a thread right after its first symlink hop (as a walk that hangs inside a
    /// dead target would), until the test lets it go.
    #[cfg(test)]
    pub(super) pause_after_hop: Option<(Arc<std::sync::Barrier>, Arc<std::sync::Barrier>)>,
}

impl WorkerFsState {
    /// The reads that wait look again whether it is their turn.
    pub(super) fn wake_line(&self) {
        self.changes.send_replace(());
    }

    /// What a read of `path` would have to wait for whether or not a slot is free: a read that was
    /// given up on, and what to say if that does not end. An error where nothing is worth waiting
    /// for: the mount hangs.
    fn in_the_way(
        &self,
        path: &Path,
        now: Instant,
    ) -> Result<Option<(UserPathError, &WorkerActiveEntry)>, UserPathError> {
        let key = resolve_mount_key(path, &self.mounts);
        // A path under a link the runner walked before is also checked against where the
        // link leads.
        let link_key = self.aliases.target_key(path, &self.mounts);
        let is_there =
            |entry: &&WorkerActiveEntry| entry.key == key || link_key.as_ref() == Some(&entry.key);
        let mut there = self.active.values().filter(is_there);
        if there.any(|entry| entry.is_hung(now)) {
            return Err(UserPathError::Hung);
        }
        // Given up on before its file was open: whether the mount answers is not known yet. By its
        // deadline it is.
        let mut there = self.active.values().filter(is_there);
        if let Some(opening) = there.find(|entry| entry.is_given_up() && !entry.opened) {
            return Ok(Some((UserPathError::Hung, opening)));
        }
        let lexical = normalize_lexical(path);
        let mut all = self.active.values();
        let same = all.find(|entry| entry.path == lexical && entry.is_given_up());
        Ok(same.map(|entry| (UserPathError::StillReading, entry)))
    }

    /// Takes a slot, which is free, for a read of `path` that is to be open by `open_deadline`.
    fn take(&mut self, path: &Path, open_deadline: Instant) -> (u64, Instant, Arc<AtomicBool>) {
        self.next_token += 1;
        let token = self.next_token;
        self.in_flight += 1;
        #[cfg(test)]
        {
            self.spawned_threads += 1;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.active.insert(
            token,
            WorkerActiveEntry {
                key: resolve_mount_key(path, &self.mounts),
                path: normalize_lexical(path),
                open_deadline,
                opened: false,
                hung: false,
                cancel: Arc::clone(&cancel),
                works_until: None,
            },
        );
        self.wake_line();
        (token, open_deadline, cancel)
    }

    /// The slot of the read `token` is free.
    pub(super) fn free_slot(&mut self, token: u64) {
        self.in_flight = self.in_flight.saturating_sub(1);
        self.active.remove(&token);
        self.wake_line();
    }
}

/// A place in the line for a slot, left when this goes: the read got one, or is not waited
/// for any more.
struct InLine {
    state: Arc<Mutex<WorkerFsState>>,
    number: u64,
}

impl Drop for InLine {
    fn drop(&mut self) {
        let mut guard = lock_or_recover(&self.state);
        guard.line.retain(|number| *number != self.number);
        guard.wake_line();
    }
}

impl WorkerFsRunner {
    /// A slot for a read of `path`, which is to be open by the time given with it. With
    /// [`WhenFull::Wait`] it comes in turn, the first in the line first: a read waits as long
    /// as one that goes on holds a slot (each is bounded by its own [`ReadBounds`](super::ReadBounds)), and
    /// [`GIVEN_UP_WAIT`] longer where all are held by reads given up on. As long it waits for one
    /// of these that is [in its way](WorkerFsState::in_the_way), but not in the line: that is for
    /// those that could read at once.
    pub(super) async fn take_slot(
        &self,
        path: &Path,
        open_timeout: Duration,
        when_full: WhenFull,
    ) -> Result<(u64, Instant, Arc<AtomicBool>), UserPathError> {
        let mut changes = lock_or_recover(&self.state).changes.subscribe();
        let mut in_line: Option<InLine> = None;
        let mut give_up_at: Option<Instant> = None;
        loop {
            // What changes from here on wakes this up again.
            changes.borrow_and_update();
            let look_again_at;
            let is_blocked;
            {
                let now = Instant::now();
                let mut guard = lock_or_recover(&self.state);
                let in_its_way = guard.in_the_way(path, now)?;
                is_blocked = in_its_way.is_some();
                let its_turn = match &in_line {
                    Some(place) => guard.line.front() == Some(&place.number),
                    None => guard.line.is_empty(),
                };
                let some_are_free = guard.in_flight < self.max_in_flight;
                if !is_blocked && its_turn && some_are_free {
                    return Ok(guard.take(path, now + open_timeout));
                }
                // The reads one of which has to end, and what to say if none does.
                let (why, waits_for) = match in_its_way {
                    Some((why, entry)) => (why, vec![entry]),
                    None if some_are_free => (UserPathError::Busy, Vec::new()),
                    None => (UserPathError::Busy, guard.active.values().collect()),
                };
                let one_ends = waits_for.iter().any(|entry| entry.will_end(now));
                give_up_at = if one_ends || waits_for.is_empty() {
                    None
                } else {
                    Some(give_up_at.unwrap_or(now + self.given_up_wait))
                };
                if when_full == WhenFull::Refuse || give_up_at.is_some_and(|at| now >= at) {
                    return Err(why);
                }
                // (One that somebody waits for is seen to by its bounds.)
                let given_up = waits_for.iter().filter(|entry| entry.is_given_up());
                let clear_at = given_up.filter_map(|entry| entry.is_clear_at());
                let clear_at = clear_at.filter(|at| *at > now);
                look_again_at = clear_at.chain(give_up_at).min();
                if in_line.is_none() && !is_blocked {
                    if guard.line.len() >= MAX_IN_LINE {
                        return Err(UserPathError::Busy);
                    }
                    guard.next_in_line += 1;
                    let number = guard.next_in_line;
                    guard.line.push_back(number);
                    in_line = Some(InLine {
                        state: Arc::clone(&self.state),
                        number,
                    });
                }
            }
            if is_blocked {
                in_line = None;
            }
            let changed = changes.changed();
            match look_again_at {
                Some(at) => {
                    let wait = at.saturating_duration_since(Instant::now());
                    let _ = crate::rt::timeout(wait, changed).await;
                }
                // (The sender lives in the state, which this runner holds.)
                None => {
                    let _ = changed.await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
