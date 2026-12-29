//! Search reaches back three months: the SDK's search backfill
//! (`EventCache::run_search_backfill`), which indexes what is stored once, then pages every
//! joined room back through the client's back-pagination queue, a week at a time; then
//! our own walk of each room, which takes it the rest of the way back to 13 weeks (see
//! [`deepen`] for why the SDK's sweep alone does not).
//!
//! It starts once a session, [`START_DELAY`] after the room list first caught up, if the
//! `search_history` setting is on. An outage during a run leaves rooms short (a request
//! that fails marks no room done, but its week is passed), so one catch-up run follows it.
//! The rules of when a run starts are [`Rules`], a plain value. The run is cancelled when
//! the setting goes off and at the end of the session (quit, logout, expiry): dropping the
//! SDK's future drops its handles, which cancels its requests, and dropping our walk lets
//! go of its room; a batch on its way completes in the SDK's own task, and nothing more
//! is asked.
//!
//! What is fetched reaches the search index a moment later, and what has not reached it
//! when the session ends is lost to it for good; [`Marks`] has the profile's next start
//! index the stored events again then. Once a run of the profile has finished, a later
//! start skips the SDK's sweep (see [`plan`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::{Span, civil};
use matrix_sdk::event_cache::{
    BackPaginationOutcome, EventCache, EventsOrigin, RoomEventCacheUpdate, RoomPagination,
    SearchBackfillStrategy, Subscriber,
};
use matrix_sdk::ruma::{MilliSecondsSinceUnixEpoch, RoomId};
use matrix_sdk::{Client, RoomState};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::MatrixEvent;
use crate::rt;

/// From the room list's first catch-up to the start: the room list, the previews and the
/// open room's first page go first, and the latest-event and read-receipt backfills, which
/// share the queue, get a head start. The once-only reindex reads the whole store.
#[cfg(not(test))]
const START_DELAY: Duration = Duration::from_secs(10);
#[cfg(test)]
const START_DELAY: Duration = Duration::ZERO;

/// Our run gives up after this. A panic in one of the queue's runs never reports its end,
/// and the SDK's sweep would wait for it for ever.
const TIME_LIMIT: Duration = Duration::from_secs(6 * 60 * 60);

/// How far the SDK's sweep and our walk go back: 13 weeks.
const BACK_DAYS: u32 = 13 * 7;

/// Our walk of one room: batches of 30 events, at most 130 of them (those read back
/// from the store included), what the SDK's sweep would take in 13 weeks.
const BATCH: u16 = 30;
const MAX_BATCHES: usize = 130;

/// After a room our walk fetched for, before the next: as the SDK's `Foreground` sweep
/// waits between rooms. A room read back from the store alone asked the server nothing.
const ROOM_PACING: Duration = Duration::from_secs(1);
/// After a room read back from the store alone, before the next: every start after the
/// first run reads each room back so, and room after room at once that kept the store
/// (and in the browser the page) busy for long stretches.
const STORED_PACING: Duration = Duration::from_millis(25);

/// After a run that fetched, how long the search index is given to take it all in before
/// [`Marks`] counts it as in. On the dev server it took 7 s after a run of 9 000 events.
const SETTLE: Duration = Duration::from_secs(30);

/// How often it is looked whether the SDK has indexed the stored events.
const INDEXED_LOOK: Duration = Duration::from_millis(20);

/// How often a batch that is loading is looked at again, for a panic another task took
/// (as in `paging::backwards`).
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// The most our walk rests after a batch: half as long as the batch took, up to this.
const MAX_REST: Duration = Duration::from_secs(1);

/// How far the fetch of older messages has got, for the search box.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum HistoryRun {
    /// The setting is off, or there is no session.
    #[default]
    Off,
    /// On, but not fetching yet: shortly after the start, or until the connection is
    /// back.
    Waiting,
    /// Fetching, back to this date ("28 Aug", see [`short_date`]).
    Running { back_to: String },
    /// Fetched, back to about this date.
    Done { back_to: String },
    /// Given up (the time limit): what came so far is found; the next start goes on.
    Stopped,
}

impl HistoryRun {
    /// Older messages are still on their way.
    pub fn fetching(&self) -> bool {
        matches!(self, Self::Waiting | Self::Running { .. })
    }
}

/// `when` for the search box, short: "28 Aug" within the year of `now`, "11 Nov 2026"
/// when it lies in another.
pub(crate) fn short_date(when: civil::Date, now: civil::Date) -> String {
    if when.year() == now.year() {
        when.strftime("%-d %b").to_string()
    } else {
        when.strftime("%-d %b %Y").to_string()
    }
}

/// The date a run that starts `today` reaches back to, as the box shows it.
fn back_to(today: civil::Date) -> String {
    let back = Span::new().days(BACK_DAYS);
    short_date(today.checked_sub(back).unwrap_or(today), today)
}

/// What changes the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    /// The setting, switched (or sent again).
    Setting(bool),
    /// The room list caught up for the first time in this session.
    CaughtUp,
    /// The sync says it is offline.
    Offline,
    /// The sync is through again after it was offline.
    Online,
    /// The run ended. `finished`: it went through (not stopped at the time limit, nor
    /// for want of an event cache or a queue).
    Ended { finished: bool },
}

/// What to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Nothing,
    /// Start a run. `delay`: wait [`START_DELAY`] first (the first start after the room
    /// list caught up); `catch_up`: it follows a run that saw an outage.
    Start {
        delay: bool,
        catch_up: bool,
    },
    /// Stop the run that is going.
    Stop,
}

/// When a run starts, as a plain value of what the session knows: never two at once, the
/// first after the room list caught up, and one catch-up per outage at most.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Rules {
    /// The setting.
    enabled: bool,
    /// The room list has caught up in this session.
    caught_up: bool,
    /// The sync said it is offline, and has not been through since.
    offline: bool,
    /// A run is going.
    running: bool,
    /// The sync was offline while a run went; kept after it ended, for the catch-up.
    saw_offline: bool,
    /// A run went through in this session without an outage: no more runs.
    done: bool,
    /// A run stopped at the time limit: none again until the setting is switched.
    halted: bool,
}

impl Rules {
    fn on(&mut self, input: Input) -> Step {
        match input {
            Input::Setting(on) => {
                self.enabled = on;
                self.halted = false;
                if !on {
                    // Off clears it all; a run stopped so has not finished.
                    self.saw_offline = false;
                    if self.running {
                        self.running = false;
                        return Step::Stop;
                    }
                    return Step::Nothing;
                }
            }
            Input::CaughtUp => self.caught_up = true,
            Input::Offline => {
                self.offline = true;
                if self.running {
                    self.saw_offline = true;
                }
            }
            Input::Online => self.offline = false,
            Input::Ended { finished } => {
                self.running = false;
                if !finished {
                    // No catch-up after it: the next run is the user's, by the setting.
                    self.halted = true;
                    self.saw_offline = false;
                } else if !self.saw_offline {
                    self.done = true;
                }
            }
        }
        if self.enabled
            && self.caught_up
            && !self.offline
            && !self.running
            && !self.done
            && !self.halted
        {
            let catch_up = self.saw_offline;
            self.running = true;
            self.saw_offline = false;
            return Step::Start {
                delay: input == Input::CaughtUp,
                catch_up,
            };
        }
        Step::Nothing
    }
}

/// What a run tells the session loop.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Report {
    /// The run `run` sent its first request: back to this date.
    Begun { run: u64, back_to: String },
    /// The run `run` ended; see [`Input::Ended`]. `clean`: it finished, and no room's
    /// walk failed on the way (see [`Deepened`]).
    Ended {
        run: u64,
        finished: bool,
        clean: bool,
    },
}

/// Sends the end of a run when dropped: also when it panicked, or was cancelled (the loop
/// has forgotten that run by then).
struct EndReport {
    reports: UnboundedSender<Report>,
    run: u64,
    finished: bool,
    clean: bool,
}

impl Drop for EndReport {
    fn drop(&mut self) {
        let _ = self.reports.send(Report::Ended {
            run: self.run,
            finished: self.finished,
            clean: self.clean,
        });
    }
}

/// The search history of one session: the rules, the run going, and what the search box
/// was told.
pub(super) struct SearchHistory {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    rules: Rules,
    /// The number of the run going; a report of another is late and ignored.
    run: u64,
    task: Option<rt::JoinHandle<()>>,
    /// The date the run going (or the last one) reaches back to, once it has begun.
    back_to: Option<String>,
    reports: UnboundedSender<Report>,
    reports_rx: UnboundedReceiver<Report>,
    shown: Option<HistoryRun>,
    /// The search index's folder, for [`Marks`]; `None`: no marks.
    index_dir: Option<PathBuf>,
    /// A run of this session has looked for what an earlier session left unindexed: it
    /// has begun (a run stopped while it waits has not looked).
    looked_for_leftovers: bool,
    /// See [`START_DELAY`].
    start_delay: Duration,
    /// See [`SETTLE`].
    settle: Duration,
    /// The run going is at its work: past its delay, not yet through.
    going: Arc<AtomicBool>,
    /// In-flight background `INDEXING` mark write from [`Self::stop_in_background`],
    /// awaited by the next run so a quick off->on toggle never races `has(INDEXING)`.
    #[cfg(not(target_family = "wasm"))]
    pending_indexing: Option<tokio::task::JoinHandle<()>>,
    /// In-flight background `DONE` mark write from [`Self::on_report`], awaited by
    /// [`Self::stop`] so shutdown or logout never races the mark write.
    #[cfg(not(target_family = "wasm"))]
    pending_done: Option<tokio::task::JoinHandle<()>>,
    /// True when `stop_in_background` scheduled an `INDEXING` mark that the next run
    /// should take ownership of even before reading disk.
    indexing_mark_pending: bool,
}

impl SearchHistory {
    /// `enabled`: the setting. `index_dir`: the search index's folder. Nothing runs before
    /// [`SearchHistory::caught_up`].
    pub(super) fn new(
        client: Client,
        events: crate::matrix::MatrixEventTx,
        enabled: bool,
        index_dir: Option<PathBuf>,
    ) -> Self {
        let (reports, reports_rx) = unbounded_channel();
        let mut history = Self {
            client,
            events,
            rules: Rules::default(),
            run: 0,
            task: None,
            back_to: None,
            reports,
            reports_rx,
            shown: None,
            index_dir,
            looked_for_leftovers: false,
            start_delay: START_DELAY,
            settle: SETTLE,
            going: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_family = "wasm"))]
            pending_indexing: None,
            #[cfg(not(target_family = "wasm"))]
            pending_done: None,
            indexing_mark_pending: false,
        };
        // The browser keeps no index and has no queue: nothing to fetch for.
        history.apply(Input::Setting(enabled && cfg!(not(target_family = "wasm"))));
        history
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.apply(Input::Setting(enabled && cfg!(not(target_family = "wasm"))));
    }

    /// The room list caught up for the first time in this session.
    pub(super) fn caught_up(&mut self) {
        self.apply(Input::CaughtUp);
    }

    pub(super) fn offline(&mut self) {
        self.apply(Input::Offline);
    }

    /// The sync is through again after it was offline.
    pub(super) fn online(&mut self) {
        self.apply(Input::Online);
    }

    /// The next report of a run, for the session loop to hand back to
    /// [`SearchHistory::on_report`]. Cancel-safe.
    pub(super) async fn next(&mut self) -> Report {
        match self.reports_rx.recv().await {
            Some(report) => report,
            // Never: `self.reports` is a sender.
            None => std::future::pending().await,
        }
    }

    pub(super) fn on_report(&mut self, report: Report) {
        match report {
            Report::Begun { run, back_to } if run == self.run && self.rules.running => {
                // It looked before it said so.
                self.looked_for_leftovers = true;
                self.back_to = Some(back_to);
                self.show();
            }
            Report::Ended {
                run,
                finished,
                clean,
            } if run == self.run && self.rules.running => {
                // The task is kept: it may be waiting for the index to settle, which the
                // end of the session cancels (see `Marks`).
                self.apply(Input::Ended { finished });
                // The profile's run went through: every room as far as it goes, and no
                // outage on the way (the rules say done only then). Written off-thread so
                // `run_session`'s `select!` never awaits a blocking write.
                if clean && self.rules.done {
                    #[cfg(not(target_family = "wasm"))]
                    {
                        self.pending_done = Marks::new(self.index_dir.clone()).put_background(DONE);
                    }
                    #[cfg(target_family = "wasm")]
                    Marks::new(self.index_dir.clone()).put_background(DONE);
                }
            }
            // Of a run that was stopped.
            Report::Begun { .. } | Report::Ended { .. } => {}
        }
    }

    /// Cancels the run going, at the end of the session, writing any needed index mark
    /// off the async runtime thread (`A4-9`) and waiting briefly for any in-flight
    /// background mark writes to settle before shutdown or logout.
    pub(super) async fn stop(&mut self) {
        self.run += 1;
        if let Some(task) = self.task.take() {
            task.abort();
            if self.going.swap(false, Ordering::Relaxed) {
                Marks::new(self.index_dir.clone()).put(INDEXING).await;
            }
        }
        #[cfg(not(target_family = "wasm"))]
        {
            if let Some(handle) = self.pending_indexing.take() {
                let _ = rt::timeout(Duration::from_secs(1), handle).await;
            }
            if let Some(handle) = self.pending_done.take() {
                let _ = rt::timeout(Duration::from_secs(1), handle).await;
            }
        }
    }

    /// Cancels a running task synchronously from state transitions without blocking the
    /// async worker thread (`A4-9`): writes the safety mark on the blocking pool.
    fn stop_in_background(&mut self) {
        self.run += 1;
        if let Some(task) = self.task.take() {
            task.abort();
            if self.going.swap(false, Ordering::Relaxed) {
                self.indexing_mark_pending = true;
                #[cfg(not(target_family = "wasm"))]
                {
                    self.pending_indexing =
                        Marks::new(self.index_dir.clone()).put_background(INDEXING);
                }
                #[cfg(target_family = "wasm")]
                Marks::new(self.index_dir.clone()).put_background(INDEXING);
            }
        }
    }

    /// Synchronous teardown fallback for [`Drop`]: only writes the mark if the task was
    /// still active when dropped without [`Self::stop`].
    fn stop_on_drop(&mut self) {
        self.run += 1;
        if let Some(task) = self.task.take() {
            task.abort();
            if self.going.swap(false, Ordering::Relaxed) {
                Marks::new(self.index_dir.clone()).put_sync(INDEXING);
            }
        }
    }

    fn apply(&mut self, input: Input) {
        match self.rules.on(input) {
            Step::Nothing => {}
            Step::Start { delay, catch_up } => {
                if catch_up {
                    tracing::info!("search history catches up after an outage");
                }
                self.stop_in_background();
                self.back_to = None;
                let ended = EndReport {
                    reports: self.reports.clone(),
                    run: self.run,
                    finished: false,
                    clean: false,
                };
                self.going = Arc::new(AtomicBool::new(false));
                let how = How {
                    delay: if delay {
                        self.start_delay
                    } else {
                        Duration::ZERO
                    },
                    leftovers: !self.looked_for_leftovers,
                    settle: self.settle,
                    going: self.going.clone(),
                    #[cfg(not(target_family = "wasm"))]
                    prev_indexing: self.pending_indexing.take(),
                    start_with_indexing: std::mem::take(&mut self.indexing_mark_pending),
                };
                let marks = Marks::new(self.index_dir.clone());
                self.task = Some(rt::spawn(run(self.client.clone(), how, marks, ended)));
            }
            Step::Stop => self.stop_in_background(),
        }
        self.show();
    }

    /// Tells the app what the box should say, when that changed.
    fn show(&mut self) {
        let rules = &self.rules;
        let now = if !rules.enabled {
            HistoryRun::Off
        } else if rules.running {
            match &self.back_to {
                Some(back_to) => HistoryRun::Running {
                    back_to: back_to.clone(),
                },
                None => HistoryRun::Waiting,
            }
        } else if rules.done {
            HistoryRun::Done {
                back_to: self
                    .back_to
                    .clone()
                    .unwrap_or_else(|| back_to(crate::time::Zone::Local.now().date())),
            }
        } else if rules.halted {
            HistoryRun::Stopped
        } else {
            HistoryRun::Waiting
        };
        if self.shown.as_ref() != Some(&now) {
            self.shown = Some(now.clone());
            let _ = self.events.send(MatrixEvent::SearchHistory(now));
        }
    }
}

impl Drop for SearchHistory {
    fn drop(&mut self) {
        self.stop_on_drop();
    }
}

/// How a run goes: `delay`: how long it waits first ([`START_DELAY`] or none);
/// `leftovers`: look for what an earlier session left unindexed (until a run of the
/// session has begun); `settle`: see [`SETTLE`]; `going`: set while it is at its work.
struct How {
    delay: Duration,
    leftovers: bool,
    settle: Duration,
    going: Arc<AtomicBool>,
    #[cfg(not(target_family = "wasm"))]
    prev_indexing: Option<tokio::task::JoinHandle<()>>,
    start_with_indexing: bool,
}

/// Small files of ours in the search index's folder, beside the SDK's `reindexed-v1`
/// (written once the SDK has indexed the stored events, after which it never does again).
/// The folder goes at logout, and with it these; `search::prune_search_dir` leaves files
/// alone. Without a folder (tests, the browser) there are none.
///
/// - `history-indexing`: a run fetched, and the index may not have all of it yet. The SDK
///   indexes what is fetched in a task of its own, from a queue in memory, a batch at a
///   time; what is queued when the session ends (quit, logout, a crash) is lost to the
///   index, though it is stored. Written before the first fetch, removed [`SETTLE`] after
///   the run. Found at a start, it has the SDK index the stored events again (by removing
///   `reindexed-v1`): CPU only, and what is in the index already is skipped.
/// - `history-done`: a run of this profile went through, clean (see [`plan`]): it
///   finished, no room's walk failed, and the sync had no outage meanwhile. Written by the
///   session, which knows of outages.
struct Marks {
    dir: Option<PathBuf>,
    /// This run wrote `history-indexing`.
    indexing: bool,
    /// Records the OS thread that executed the last blocking mark I/O,
    /// proving real production `has`/`put`/`remove` run off the async worker thread.
    #[cfg(all(test, not(target_family = "wasm")))]
    last_io_thread: Arc<std::sync::Mutex<Option<std::thread::ThreadId>>>,
}

/// The SDK's own (`matrix_sdk::search_index`, `REINDEX_MARKER`; matrix-sdk is pinned).
const REINDEXED: &str = "reindexed-v1";
const INDEXING: &str = "history-indexing";
const DONE: &str = "history-done";

impl Marks {
    fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            indexing: false,
            #[cfg(all(test, not(target_family = "wasm")))]
            last_io_thread: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    fn take_last_io_thread(&self) -> Option<std::thread::ThreadId> {
        crate::locks::lock_or_recover(&self.last_io_thread).take()
    }

    #[cfg(not(target_family = "wasm"))]
    fn put_file_sync(dir: &std::path::Path, name: &str) {
        if let Err(err) =
            std::fs::create_dir_all(dir).and_then(|()| std::fs::write(dir.join(name), b""))
        {
            tracing::warn!(why = %crate::logsafe::kind(&err), "search history: could not write a mark");
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn remove_file_sync(dir: &std::path::Path, name: &str) {
        if let Err(err) = std::fs::remove_file(dir.join(name))
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(why = %crate::logsafe::kind(&err), "search history: could not remove a mark");
        }
    }

    async fn has(&self, name: &'static str) -> bool {
        #[cfg(not(target_family = "wasm"))]
        if let Some(dir) = self.dir.clone() {
            #[cfg(test)]
            let recorded = Arc::clone(&self.last_io_thread);
            return tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                {
                    *crate::locks::lock_or_recover(&recorded) = Some(std::thread::current().id());
                }
                dir.join(name).exists()
            })
            .await
            .unwrap_or(false);
        }
        let _ = (&self.dir, name);
        false
    }

    async fn put(&self, name: &'static str) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(dir) = self.dir.clone() {
            #[cfg(test)]
            let recorded = Arc::clone(&self.last_io_thread);
            let _ = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                {
                    *crate::locks::lock_or_recover(&recorded) = Some(std::thread::current().id());
                }
                Self::put_file_sync(&dir, name);
            })
            .await;
        }
        let _ = (&self.dir, name);
    }

    #[cfg(not(target_family = "wasm"))]
    fn put_background(&self, name: &'static str) -> Option<tokio::task::JoinHandle<()>> {
        let dir = self.dir.clone()?;
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            Some(handle.spawn_blocking(move || Self::put_file_sync(&dir, name)))
        } else {
            Self::put_file_sync(&dir, name);
            None
        }
    }

    #[cfg(target_family = "wasm")]
    fn put_background(&self, name: &'static str) {
        let _ = (&self.dir, name);
    }

    fn put_sync(&self, name: &'static str) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(dir) = &self.dir {
            Self::put_file_sync(dir, name);
        }
        let _ = (&self.dir, name);
    }

    async fn remove(&self, name: &'static str) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(dir) = self.dir.clone() {
            #[cfg(test)]
            let recorded = Arc::clone(&self.last_io_thread);
            let _ = tokio::task::spawn_blocking(move || {
                #[cfg(test)]
                {
                    *crate::locks::lock_or_recover(&recorded) = Some(std::thread::current().id());
                }
                Self::remove_file_sync(&dir, name);
            })
            .await;
        }
        let _ = (&self.dir, name);
    }

    /// An earlier session ended before the index had all a run fetched: the SDK is to
    /// index the stored events again.
    async fn catch_up_on_leftovers(&self) {
        if self.has(INDEXING).await {
            tracing::info!("search history: the index missed some of the last run; it is redone");
            self.remove(REINDEXED).await;
        }
    }

    /// Before anything is fetched that the index has yet to take in.
    async fn fetching(&mut self) {
        if !self.indexing {
            self.indexing = true;
            self.put(INDEXING).await;
        }
    }
}

/// How much of the SDK's sweep a run starts with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sweep {
    /// All of it, paced as the design has it: the last week of every room first, a second
    /// between rooms.
    Whole,
    /// The index of the stored events, which comes before it and which there is no other way
    /// to (0.21): see [`index_stored`].
    Index,
}

/// Whether a run starts with the SDK's sweep, and with how much of it. The first run of a
/// profile does. Once one has gone through, the sweep has nothing of its own left to do: our
/// walk reads what is stored and fills what the store lacks, in the same order. Its index of
/// the stored events is still needed when it is due (`reindexed-v1` gone, say after
/// [`Marks::catch_up_on_leftovers`]).
fn plan(went_through_before: bool, index_due: bool) -> Option<Sweep> {
    if !went_through_before {
        Some(Sweep::Whole)
    } else if index_due {
        Some(Sweep::Index)
    } else {
        None
    }
}

/// Has the SDK index the stored events, and stops its sweep there. Since 0.21 the sweep takes
/// up to 10 batches a room and week from the server on top of what is stored, so each one went
/// on past [`MAX_BATCHES`] in a very busy room. The SDK says that the index is done with its
/// mark; if it cannot write that, the sweep goes through. (Without a folder for marks every run
/// counts as the first, and [`plan`] has all of the sweep.)
/// Paced, so that of all rooms only the first one is asked for before the mark is seen.
async fn index_stored(cache: &EventCache, marks: &Marks) {
    let indexed = async {
        while !marks.has(REINDEXED).await {
            rt::sleep(INDEXED_LOOK).await;
        }
    };
    tokio::select! {
        () = cache.run_search_backfill(SearchBackfillStrategy::Foreground) => {}
        () = indexed => {}
    }
}

/// One run: wait, then the SDK's sweep (see [`plan`]) and our walk, under the time limit.
/// `ended` says how it ended when it is dropped, also when the task is cancelled or
/// panics; it is sent as soon as the run is through, before the index settles.
async fn run(client: Client, how: How, mut marks: Marks, mut ended: EndReport) {
    if !how.delay.is_zero() {
        rt::sleep(how.delay).await;
    }
    let Some(cache) = super::cache::of(&client) else {
        return;
    };
    // Without it `run_search_backfill` returns at once, having fetched nothing.
    if cache.back_pagination_queue().is_none() {
        tracing::warn!("search history: the client has no back-pagination queue");
        return;
    }
    #[cfg(not(target_family = "wasm"))]
    if let Some(prev) = how.prev_indexing {
        let _ = prev.await;
    }
    if how.leftovers {
        marks.catch_up_on_leftovers().await;
    }
    // A mark of this session's last run, stopped before the index settled: this run takes
    // it over, and removes it once it has settled in turn.
    marks.indexing = how.start_with_indexing || marks.has(INDEXING).await;
    let sweep = plan(marks.has(DONE).await, !marks.has(REINDEXED).await);
    let rooms = client.joined_rooms().len();
    tracing::info!(rooms, sweep = sweep.is_some(), "search history started");
    how.going.store(true, Ordering::Relaxed);
    // After the look for leftovers: the session counts it as done from here.
    let _ = ended.reports.send(Report::Begun {
        run: ended.run,
        back_to: back_to(crate::time::Zone::Local.now().date()),
    });
    let started = crate::time::Instant::now();
    let work = async {
        if sweep.is_some() {
            marks.fetching().await;
        }
        match sweep {
            Some(Sweep::Whole) => {
                let paced = SearchBackfillStrategy::Foreground;
                cache.run_search_backfill(paced).await;
            }
            Some(Sweep::Index) => index_stored(cache, &marks).await,
            None => {}
        }
        deepen(&client, cache, &mut marks).await
    };
    match rt::timeout(TIME_LIMIT, work).await {
        // Stopped, as at the time limit: the setting may try again.
        Ok(Deepened::Panicked) => tracing::warn!("search history stopped: the SDK failed"),
        Ok(deepened) => {
            let elapsed_s = started.elapsed().as_secs();
            let short = deepened == Deepened::Short;
            tracing::info!(elapsed_s, short, "search history done");
            ended.finished = true;
            ended.clean = !short;
        }
        Err(_) => tracing::warn!("search history stopped at the time limit"),
    }
    how.going.store(false, Ordering::Relaxed);
    // The box says so now; the index may still be taking in the last batches. The client
    // goes, so a session that ends meanwhile is not held up (and this task is cancelled).
    drop(ended);
    drop(client);
    if marks.indexing {
        rt::sleep(how.settle).await;
        marks.remove(INDEXING).await;
    }
}

/// Takes every room the rest of the way back, one room at a time.
///
/// The SDK's sweep takes at most 10 batches a room and week from the server, so a room that
/// was busy for a while and then quiet is left short of 13 weeks. (Up to 0.20 it counted
/// those read back from the store too, and ended after about 300 events.)
///
/// Here each room is held while it is walked, so every batch goes on from the last: back
/// to 13 weeks, the room's start, or [`MAX_BATCHES`]. One room at a time, so at most one
/// room's older events are in memory; the room shrinks back when it is let go.
async fn deepen(client: &Client, cache: &EventCache, marks: &mut Marks) -> Deepened {
    let back_ms = u64::from(BACK_DAYS) * 24 * 60 * 60 * 1000;
    let oldest = u64::from(MilliSecondsSinceUnixEpoch::now().get()).saturating_sub(back_ms);
    let mut rooms = client.joined_rooms();
    rooms.retain(|room| !room.is_space());
    rooms.sort_by_key(|room| std::cmp::Reverse(room.recency_stamp()));
    let mut asked = false;
    let mut walked = false;
    let mut short = false;
    for room in &rooms {
        // Left during the run (as the SDK's queue checks too).
        if room.state() != RoomState::Joined {
            continue;
        }
        if asked {
            rt::sleep(ROOM_PACING).await;
        } else if walked {
            rt::sleep(STORED_PACING).await;
        }
        walked = true;
        match walk(cache, room.room_id(), oldest, marks).await {
            Walked::Panicked => return Deepened::Panicked,
            Walked::Fetched => asked = true,
            Walked::Stored => asked = false,
            // It may have come from the server, so the next room waits its second too: a
            // failing server is not asked room after room at once.
            Walked::Failed => {
                asked = true;
                short = true;
            }
        }
    }
    if short {
        Deepened::Short
    } else {
        Deepened::Through
    }
}

/// How the walk of every room went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deepened {
    /// Every room as far as it goes.
    Through,
    /// To the last room, but some room's walk failed (an outage, a server error), so it is
    /// short: the run is done for the session, and the profile's first run is still to come.
    Short,
    /// The SDK panicked, and the walk ended there.
    Panicked,
}

/// How the walk of a room went.
enum Walked {
    /// It fetched from the server.
    Fetched,
    /// It read the store alone.
    Stored,
    /// A batch failed (from the server or not), or the room could not be had: the room is
    /// left short.
    Failed,
    /// The SDK panicked: the walk had better end.
    Panicked,
}

/// Walks one room back to `oldest` (ms since the epoch).
async fn walk(cache: &EventCache, room_id: &RoomId, oldest: u64, marks: &mut Marks) -> Walked {
    let Ok((room, _handles)) = cache.room(room_id).await else {
        return Walked::Failed;
    };
    // Held while it is walked: the room keeps what was loaded in memory. What it hears
    // tells a batch from the server from one read back from the store.
    let Ok((loaded, mut held)) = room.subscribe().await else {
        return Walked::Failed;
    };
    // What the room has loaded already counts towards the limit, as the walk goes on from
    // there: a room that is open, or one the SDK's sweep began to read.
    let loaded = loaded.len() / usize::from(BATCH);
    let mut walked = Walked::Stored;
    let pagination = room.pagination();
    let mut rest = Duration::ZERO;
    for n in loaded..MAX_BATCHES {
        // It rests half as long as the last batch took: next to nothing after one read
        // back from the store, more after a slow server. The server, the app's own
        // requests (ours does not go through the SDK's queue) and the search index, which
        // takes what is fetched one batch at a time, get a share of the time.
        if n > loaded {
            rt::sleep(rest).await;
        }
        let started = crate::time::Instant::now();
        let answer = page(&pagination).await;
        if from_the_server(&mut held) {
            walked = Walked::Fetched;
            marks.fetching().await;
        }
        let outcome = match answer {
            Ok(Some(outcome)) => outcome,
            // An error: this room is left as it is.
            Ok(None) => return Walked::Failed,
            Err(()) => return Walked::Panicked,
        };
        // Newest first, so the oldest is last.
        let reached = outcome
            .events
            .iter()
            .rev()
            .find_map(|event| event.timestamp())
            .is_some_and(|ts| u64::from(ts.get()) <= oldest);
        if outcome.reached_start || outcome.events.is_empty() || reached {
            return walked;
        }
        rest = (started.elapsed() / 2).min(MAX_REST);
    }
    walked
}

/// Whether the room heard of events from the server's pages since it was last asked (or
/// heard too much to tell). A page of the SDK's tells the room before it answers.
fn from_the_server(held: &mut Subscriber<RoomEventCacheUpdate>) -> bool {
    use tokio::sync::broadcast::error::TryRecvError;
    let mut fetched = false;
    loop {
        match held.try_recv() {
            Ok(RoomEventCacheUpdate::UpdateTimelineEvents(diffs)) => {
                fetched |= matches!(diffs.origin, EventsOrigin::Pagination);
            }
            Ok(_) => {}
            Err(TryRecvError::Lagged(_)) => fetched = true,
            Err(TryRecvError::Empty | TryRecvError::Closed) => return fetched,
        }
    }
}

/// One batch of the room's older events; `Ok(None)` on an error, `Err` if the SDK
/// panicked (matrix-rust-sdk #5416, see `paging::backwards`), looked at again every
/// [`LOOK_AGAIN`] while it loads. Nothing of the error or the panic is kept. Unlike
/// `paging::backwards` it does not clear the event caches: from the background that would
/// empty the open room's timeline under the user; the user's own paging of that room
/// clears them if the panic comes back there.
async fn page(pagination: &RoomPagination) -> Result<Option<BackPaginationOutcome>, ()> {
    let batch = crate::crash::catch_unwind_future(pagination.run_backwards_once(BATCH));
    futures::pin_mut!(batch);
    let answer = loop {
        tokio::select! {
            biased;
            answer = &mut batch => break answer,
            // Only so that `batch` is polled again.
            () = rt::sleep(LOOK_AGAIN) => {}
        }
    };
    match answer {
        Ok(Ok(outcome)) => Ok(Some(outcome)),
        Ok(Err(_)) => Ok(None),
        Err(_) => {
            tracing::warn!("search history: the SDK panicked while loading older messages");
            Err(())
        }
    }
}

#[cfg(test)]
mod tests;
