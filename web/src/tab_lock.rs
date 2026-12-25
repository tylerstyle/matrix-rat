//! Pure state machines for single-tab browser session locking (`A1-8`, `A1-9`):
//!
//! 1. [`FreezeState`]: Page Lifecycle `freeze` / `resume` transitions so a frozen tab
//!    pauses sync and releases `mr.worker` while keeping `mr.page`, letting another tab's
//!    `"Use here"` take over immediately without deadlocking, and guaranteeing a resumed
//!    tab never touches IndexedDB if `mr.page` was stolen while frozen.
//! 2. [`WaitOutcome`]: bounded `Mode::Wait` timeout transitions (`WAITING` -> `WAITING_LONG`
//!    -> `WAITING_TIMED_OUT` with Retry / Cancel).
//! 3. [`PeerMsg`] & [`PeerRole`]: lightweight `BroadcastChannel("mr.tab")` / `storage`
//!    event fallback protocol when `navigator.locks` is unavailable.
//!
//! Kept DOM-free so every transition is unit-tested natively (`cargo test -p matrix-rat-web`).

/// Delay before escalating `WAITING` to `WAITING_LONG`, in milliseconds.
pub const WORKER_WAIT_LONG_MS: u64 = 3_000;
/// Bounded maximum time to wait for another tab's `mr.worker` lock before aborting and
/// offering Retry / Cancel, in milliseconds (`A1-8`).
pub const WORKER_WAIT_TIMEOUT_MS: u64 = 12_000;

/// `BroadcastChannel` name used when `navigator.locks` is unavailable.
pub const PEER_CHANNEL: &str = "mr.tab";
/// `localStorage` key used as fallback signalling bus when `BroadcastChannel` is unavailable.
pub const PEER_STORAGE_BUS: &str = "mr.tab_bus";
/// `localStorage` key storing the active peer-lock owner's `<16hex>:<epoch_ms>`
/// heartbeat so a new tab treats a fresh heartbeat as an active owner even if no `alive`
/// reply arrives within 250 ms (`L1`), and a waking tab detects takeover after `freeze`.
pub const PEER_STORAGE_OWNER: &str = "mr.tab_owner";
/// How long a new tab listens for `alive` replies during fallback peer probe (ms).
pub const PEER_PROBE_WAIT_MS: u64 = 250;
/// How long a taking-over tab waits for a live peer's `stopping` / `stopped` ack before
/// checking whether the prior owner's heartbeat is still fresh (`L1`).
pub const PEER_STEAL_ACK_MS: u64 = 400;
/// Maximum time a taking-over tab waits for `stopped` after receiving `stopping` (ms).
pub const PEER_STEAL_STOP_TIMEOUT_MS: u64 = 10_000;
/// How often a fallback peer-lock owner refreshes its `mr.tab_owner` heartbeat (ms, `L1`).
pub const PEER_HEARTBEAT_INTERVAL_MS: u64 = 3_000;
/// Maximum age of `mr.tab_owner` heartbeat still considered an active owner (ms, `L1`).
pub const PEER_HEARTBEAT_FRESH_MS: u64 = 10_000;
/// Small forward clock-skew tolerance when comparing `mr.tab_owner` timestamps (ms).
pub const PEER_HEARTBEAT_FUTURE_SKEW_MS: u64 = 5_000;

/// Exact ASCII hex length of a random per-tab ID (64 random bits; zero user/session data).
pub const TAB_ID_HEX_LEN: usize = 16;
const MAX_PEER_FRAME_BYTES: usize = 64;

/// Lifecycle state of the active tab's `mr.worker` lock across `freeze` / `resume`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeState {
    Running,
    Frozen,
    Resuming { generation: u64 },
    TakenOver,
}

/// Action to execute synchronously on `document` `"freeze"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeAction {
    /// Flush draft, pause sync, and release `mr.worker` synchronously while keeping `mr.page`.
    PauseAndReleaseWorker,
    /// Tab re-froze while a previous resume's `take(WORKER)` was still in flight.
    AbortPendingResume,
    /// Already frozen or taken over: nothing to do.
    None,
}

/// Action to execute on `document` `"resume"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAction {
    /// `mr.page` was stolen while frozen: stop the shell immediately without touching IndexedDB.
    StopTakenOver,
    /// Attempt to re-acquire `mr.worker` for `generation` before resuming sync.
    ReacquireWorker { generation: u64 },
    /// Already running, resuming, or taken over: nothing to do.
    None,
}

/// Decision after an in-flight `take(WORKER, Mode::IfAvailable)` settles during resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReacquireDecision {
    /// Store the re-acquired `mr.worker`, resume sync, and nudge sync.
    KeepAndResumeSync,
    /// Stale resume attempt resolved with a lock after a newer freeze/resume: release it
    /// immediately without disarming the fence or resuming sync.
    ReleaseStale,
    /// Stale resume attempt resolved without a lock: ignore without touching fence or sync.
    Ignore,
    /// Another tab stole `mr.page` or holds `mr.worker`: release any acquired lock and stop.
    ReleaseAndStopTakenOver,
    /// Already taken over and no lock was acquired: ensure stopped cleanly.
    StopTakenOver,
}

/// Tracks freeze/resume lock ownership transitions for one running session tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FreezeTracker {
    state: FreezeState,
    generation: u64,
}

impl Default for FreezeTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FreezeTracker {
    pub const fn new() -> Self {
        Self {
            state: FreezeState::Running,
            generation: 0,
        }
    }

    pub const fn state(&self) -> FreezeState {
        self.state
    }

    /// Handles `document` `"freeze"`.
    pub fn on_freeze(&mut self) -> FreezeAction {
        match self.state {
            FreezeState::Running => {
                self.generation = self.generation.wrapping_add(1);
                self.state = FreezeState::Frozen;
                FreezeAction::PauseAndReleaseWorker
            }
            FreezeState::Resuming { .. } => {
                self.generation = self.generation.wrapping_add(1);
                self.state = FreezeState::Frozen;
                FreezeAction::AbortPendingResume
            }
            FreezeState::Frozen | FreezeState::TakenOver => FreezeAction::None,
        }
    }

    /// Handles `document` `"resume"`, given whether `mr.page` was already detected as stolen.
    pub fn on_resume(&mut self, page_stolen: bool) -> ResumeAction {
        if page_stolen {
            self.generation = self.generation.wrapping_add(1);
            self.state = FreezeState::TakenOver;
            return ResumeAction::StopTakenOver;
        }
        match self.state {
            FreezeState::Frozen => {
                self.generation = self.generation.wrapping_add(1);
                let generation = self.generation;
                self.state = FreezeState::Resuming { generation };
                ResumeAction::ReacquireWorker { generation }
            }
            FreezeState::Running | FreezeState::Resuming { .. } | FreezeState::TakenOver => {
                ResumeAction::None
            }
        }
    }

    /// Handles settlement of `take(WORKER, Mode::IfAvailable)` started for `generation`.
    pub fn on_worker_reacquired(
        &mut self,
        generation: u64,
        acquired: bool,
        page_stolen: bool,
        page_stopped: bool,
    ) -> ReacquireDecision {
        // A page that has already stopped (quit, crashed, or errored) must release
        // `mr.worker` immediately instead of holding it until the tab closes, without
        // overwriting its stopped/crash overlay with a takeover message.
        if page_stopped {
            self.generation = self.generation.wrapping_add(1);
            self.state = FreezeState::TakenOver;
            return if acquired {
                ReacquireDecision::ReleaseStale
            } else {
                ReacquireDecision::Ignore
            };
        }
        if page_stolen || self.state == FreezeState::TakenOver {
            self.state = FreezeState::TakenOver;
            return if acquired {
                ReacquireDecision::ReleaseAndStopTakenOver
            } else {
                ReacquireDecision::StopTakenOver
            };
        }
        match self.state {
            FreezeState::Resuming { generation: cur } if cur == generation => {
                if acquired {
                    self.state = FreezeState::Running;
                    ReacquireDecision::KeepAndResumeSync
                } else {
                    self.state = FreezeState::TakenOver;
                    ReacquireDecision::StopTakenOver
                }
            }
            FreezeState::Frozen | FreezeState::Resuming { .. } | FreezeState::Running => {
                if acquired {
                    ReacquireDecision::ReleaseStale
                } else {
                    ReacquireDecision::Ignore
                }
            }
            FreezeState::TakenOver => {
                if acquired {
                    ReacquireDecision::ReleaseAndStopTakenOver
                } else {
                    ReacquireDecision::StopTakenOver
                }
            }
        }
    }

    /// Marks the session as taken over (`mr.page` stolen by another tab). Returns `true`
    /// only on the first transition into [`FreezeState::TakenOver`].
    pub fn on_page_stolen(&mut self) -> bool {
        if self.state == FreezeState::TakenOver {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.state = FreezeState::TakenOver;
        true
    }
}

/// Result of awaiting `mr.worker` during bounded `Mode::Wait`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    Held,
    TimedOut,
    Failed,
}

/// Next step after a bounded `Mode::Wait` for `mr.worker` finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    StartShell,
    AlreadyLostRelease,
    AlreadyLostNoLock,
    TimedOutOfferRetry,
    FailedStop,
}

/// Decides how `go()` proceeds after bounded `Mode::Wait` finishes (`A1-8`).
pub const fn wait_worker_outcome(page_lost: bool, result: WaitResult) -> WaitOutcome {
    match (page_lost, result) {
        (true, WaitResult::Held) => WaitOutcome::AlreadyLostRelease,
        (true, WaitResult::TimedOut | WaitResult::Failed) => WaitOutcome::AlreadyLostNoLock,
        (false, WaitResult::Held) => WaitOutcome::StartShell,
        (false, WaitResult::TimedOut) => WaitOutcome::TimedOutOfferRetry,
        (false, WaitResult::Failed) => WaitOutcome::FailedStop,
    }
}

/// Validates a 16-char lowercase hex peer tab identifier (zero user/session data).
pub fn is_valid_tab_id(id: &str) -> bool {
    id.len() == TAB_ID_HEX_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Formats 8 random bytes into a 16-char lowercase hex tab identifier.
pub fn format_tab_id(random: [u8; 8]) -> String {
    let mut out = String::with_capacity(TAB_ID_HEX_LEN);
    for byte in random {
        use core::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Wire messages exchanged over `BroadcastChannel("mr.tab")` (or `storage` fallback)
/// when `navigator.locks` is unavailable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerMsg {
    /// New tab asking whether any live tab currently owns the session.
    Probe(String),
    /// Owning tab replying that it currently runs the session.
    Alive(String),
    /// Taking-over tab ("Use here") instructing the current owner to stop.
    Steal(String),
    /// Current owner acknowledging takeover and beginning worker shutdown.
    Stopping(String),
    /// Previous owner confirming its worker has stopped and closed IndexedDB.
    Stopped(String),
}

impl PeerMsg {
    pub fn sender(&self) -> &str {
        match self {
            Self::Probe(id)
            | Self::Alive(id)
            | Self::Steal(id)
            | Self::Stopping(id)
            | Self::Stopped(id) => id,
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Self::Probe(id) => format!("probe:{id}"),
            Self::Alive(id) => format!("alive:{id}"),
            Self::Steal(id) => format!("steal:{id}"),
            Self::Stopping(id) => format!("stopping:{id}"),
            Self::Stopped(id) => format!("stopped:{id}"),
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() || raw.len() > MAX_PEER_FRAME_BYTES {
            return None;
        }
        let (kind, id) = raw.split_once(':')?;
        if !is_valid_tab_id(id) {
            return None;
        }
        let id = id.to_owned();
        match kind {
            "probe" => Some(Self::Probe(id)),
            "alive" => Some(Self::Alive(id)),
            "steal" => Some(Self::Steal(id)),
            "stopping" => Some(Self::Stopping(id)),
            "stopped" => Some(Self::Stopped(id)),
            _ => None,
        }
    }
}

/// Wraps a [`PeerMsg`] with a monotonic sequence number so `localStorage.setItem` always
/// fires a `storage` event in sibling tabs even for repeated identical messages.
pub fn encode_storage_frame(seq: u64, msg: &PeerMsg) -> String {
    format!("{seq}:{}", msg.encode())
}

/// Parses a `localStorage` `"mr.tab_bus"` value back into a [`PeerMsg`].
pub fn parse_storage_frame(raw: &str) -> Option<PeerMsg> {
    if raw.is_empty() || raw.len() > MAX_PEER_FRAME_BYTES {
        return None;
    }
    let (seq, rest) = raw.split_once(':')?;
    if seq.is_empty() || seq.len() > 20 || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    PeerMsg::parse(rest)
}

/// Effect of receiving a [`PeerMsg`] in a peer-lock owner tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerReaction {
    Ignore,
    ReplyAlive,
    YieldToStealer,
}

/// Pure reaction rule for an active peer-lock owner receiving `msg`.
pub fn owner_reaction(own_id: &str, already_lost: bool, msg: &PeerMsg) -> OwnerReaction {
    if already_lost || msg.sender() == own_id {
        return OwnerReaction::Ignore;
    }
    match msg {
        PeerMsg::Probe(_) => OwnerReaction::ReplyAlive,
        PeerMsg::Steal(_) => OwnerReaction::YieldToStealer,
        PeerMsg::Alive(_) | PeerMsg::Stopping(_) | PeerMsg::Stopped(_) => OwnerReaction::Ignore,
    }
}

/// Effect of receiving a [`PeerMsg`] while a taking-over tab waits for the prior owner to stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StealReaction {
    Ignore,
    PeerStopping,
    PeerStopped,
}

/// Pure reaction rule for a stealing tab awaiting handoff from another tab.
pub fn steal_reaction(own_id: &str, msg: &PeerMsg) -> StealReaction {
    if msg.sender() == own_id {
        return StealReaction::Ignore;
    }
    match msg {
        PeerMsg::Stopping(_) => StealReaction::PeerStopping,
        PeerMsg::Stopped(_) => StealReaction::PeerStopped,
        PeerMsg::Probe(_) | PeerMsg::Alive(_) | PeerMsg::Steal(_) => StealReaction::Ignore,
    }
}

/// Formats a `mr.tab_owner` heartbeat value (`<16hex>:<epoch_ms>`, zero user data, `L1`).
pub fn format_peer_owner(tab_id: &str, now_ms: f64) -> String {
    let ts = if now_ms.is_finite() && now_ms >= 0.0 {
        now_ms.floor() as u64
    } else {
        0
    };
    format!("{tab_id}:{ts}")
}

/// Parses a `mr.tab_owner` value (`<16hex>:<epoch_ms>`, or legacy bare `<16hex>`).
/// Returns `(tab_id, optional_timestamp_ms)`.
pub fn parse_peer_owner(raw: &str) -> Option<(&str, Option<u64>)> {
    if raw.is_empty() || raw.len() > MAX_PEER_FRAME_BYTES {
        return None;
    }
    if let Some((id, ts_str)) = raw.split_once(':') {
        if !is_valid_tab_id(id)
            || ts_str.is_empty()
            || ts_str.len() > 20
            || !ts_str.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let ts = ts_str.parse::<u64>().ok()?;
        Some((id, Some(ts)))
    } else if is_valid_tab_id(raw) {
        Some((raw, None))
    } else {
        None
    }
}

/// Returns `true` iff `stored` matches our own `tab_id` (used when cleaning up
/// `mr.tab_owner` on stop or normal `pagehide` exit, Nit 5).
pub fn is_own_peer_owner(own_id: &str, stored: Option<&str>) -> bool {
    stored
        .and_then(parse_peer_owner)
        .is_some_and(|(id, _)| id == own_id)
}

/// Returns `true` iff another tab wrote a fresh `mr.tab_owner` heartbeat within
/// [`PEER_HEARTBEAT_FRESH_MS`] of `now_ms` (`L1`): used both during initial peer probe
/// (when a busy/throttled owner misses the 250 ms `alive` window) and on an
/// unacknowledged `steal` (showing Retry instead of starting concurrently).
pub fn has_fresh_peer_owner(own_id: &str, stored: Option<&str>, now_ms: f64) -> bool {
    if !now_ms.is_finite() || now_ms < 0.0 {
        return false;
    }
    let Some((id, Some(ts))) = stored.and_then(parse_peer_owner) else {
        return false;
    };
    if id == own_id {
        return false;
    }
    let now = now_ms.floor() as u64;
    if ts > now {
        ts.saturating_sub(now) <= PEER_HEARTBEAT_FUTURE_SKEW_MS
    } else {
        now.saturating_sub(ts) <= PEER_HEARTBEAT_FRESH_MS
    }
}

/// Whether a peer-lock owner waking from `freeze` has been replaced by another tab
/// (checked via `localStorage` `mr.tab_owner` when `BroadcastChannel` missed `steal`): the
/// session is this tab's only while the entry still names it. Nobody named is what a tab
/// leaves that took the session over and was closed.
pub fn peer_owner_stolen(own_id: &str, stored_owner: Option<&str>) -> bool {
    !is_own_peer_owner(own_id, stored_owner)
}

/// What a peer-lock owner does when its heartbeat is due, and when another tab asks
/// whether it is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heartbeat {
    /// The session is its own: it writes its entry, and answers.
    Write,
    /// It cannot say: it writes nothing and answers nobody.
    Skip,
    /// Another tab has the session: it stops.
    TakenOver,
}

/// What the owner does with the entry it finds. Its own it renews; it also writes one where
/// there is none, while it could not write one yet (`written`: whether it ever could; a full
/// storage refuses it). Its entry gone, it was taken over, as in [`peer_owner_stolen`].
///
/// While its write fence is up (`fenced`: the page is frozen, or its module ended) it leaves
/// the entry alone, whosever it is. An overdue timer or a tab's question can come before the
/// page hears that it is awake: an entry written then would name this tab, and the wake-up
/// would take the session for its own.
pub fn heartbeat(
    own_id: &str,
    stored_owner: Option<&str>,
    written: bool,
    fenced: bool,
) -> Heartbeat {
    if fenced {
        return Heartbeat::Skip;
    }
    let own = match stored_owner.and_then(parse_peer_owner) {
        Some((owner, _)) => owner == own_id,
        None => !written,
    };
    if own {
        Heartbeat::Write
    } else {
        Heartbeat::TakenOver
    }
}

/// Whether an unacknowledged `steal` (no `stopping`/`stopped` within `PEER_STEAL_ACK_MS`)
/// should offer Retry rather than starting concurrently: returns `true` whenever another
/// tab still holds a fresh `mr.tab_owner` heartbeat.
pub fn peer_unacked_steal_should_retry(
    own_id: &str,
    stored_owner: Option<&str>,
    now_ms: f64,
) -> bool {
    has_fresh_peer_owner(own_id, stored_owner, now_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freeze_releases_worker_and_resume_reacquires_before_resuming_sync() {
        let mut tracker = FreezeTracker::new();
        assert_eq!(tracker.state(), FreezeState::Running);

        // Freeze pauses sync & releases `mr.worker` once; repeated freeze is a no-op.
        assert_eq!(tracker.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        assert_eq!(tracker.state(), FreezeState::Frozen);
        assert_eq!(tracker.on_freeze(), FreezeAction::None);

        // Resume with `mr.page` still ours asks to re-acquire `mr.worker`.
        let ResumeAction::ReacquireWorker { generation } = tracker.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(tracker.state(), FreezeState::Resuming { generation });

        // Re-acquiring `mr.worker` succeeds -> resume sync.
        assert_eq!(
            tracker.on_worker_reacquired(generation, true, false, false),
            ReacquireDecision::KeepAndResumeSync
        );
        assert_eq!(tracker.state(), FreezeState::Running);
    }

    #[test]
    fn resume_after_page_stolen_while_frozen_stops_without_touching_indexeddb() {
        let mut tracker = FreezeTracker::new();
        assert_eq!(tracker.on_freeze(), FreezeAction::PauseAndReleaseWorker);

        // Another tab stole `mr.page` while we were frozen -> resume stops immediately.
        assert_eq!(tracker.on_resume(true), ResumeAction::StopTakenOver);
        assert_eq!(tracker.state(), FreezeState::TakenOver);
        // Subsequent freeze/resume events do nothing.
        assert_eq!(tracker.on_freeze(), FreezeAction::None);
        assert_eq!(tracker.on_resume(false), ResumeAction::None);
    }

    #[test]
    fn resume_failing_worker_reacquire_or_refreeze_mid_resume_handles_locks_safely() {
        // Case 1: Tab re-freezes while `take(WORKER)` is in flight -> stale lock released immediately.
        let mut tracker = FreezeTracker::new();
        assert_eq!(tracker.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        let ResumeAction::ReacquireWorker { generation } = tracker.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(tracker.on_freeze(), FreezeAction::AbortPendingResume);
        assert_eq!(
            tracker.on_worker_reacquired(generation, true, false, false),
            ReacquireDecision::ReleaseStale
        );
        assert_eq!(tracker.state(), FreezeState::Frozen);

        // Stale generation settling without a lock while Frozen must be ignored (never
        // disarm the write fence or resume sync without holding `mr.worker`).
        assert_eq!(
            tracker.on_worker_reacquired(generation, false, false, false),
            ReacquireDecision::Ignore
        );
        assert_eq!(tracker.state(), FreezeState::Frozen);

        // Stale generation settling during a newer resume generation must also be ignored
        // when !acquired and released when acquired, without altering the active resume.
        let ResumeAction::ReacquireWorker { generation: gen2 } = tracker.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(
            tracker.on_worker_reacquired(generation, false, false, false),
            ReacquireDecision::Ignore
        );
        assert_eq!(
            tracker.on_worker_reacquired(generation, true, false, false),
            ReacquireDecision::ReleaseStale
        );
        assert_eq!(tracker.state(), FreezeState::Resuming { generation: gen2 });

        // Case 2: Another tab holds `mr.worker` on resume -> stop cleanly.
        assert_eq!(
            tracker.on_worker_reacquired(gen2, false, false, false),
            ReacquireDecision::StopTakenOver
        );
        assert_eq!(tracker.state(), FreezeState::TakenOver);

        // Stale generation settling while Running also ignores (!acquired) or releases (acquired).
        let mut t_run = FreezeTracker::new();
        assert_eq!(t_run.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        let ResumeAction::ReacquireWorker { generation: g_old } = t_run.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(t_run.on_freeze(), FreezeAction::AbortPendingResume);
        let ResumeAction::ReacquireWorker { generation: g_cur } = t_run.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(
            t_run.on_worker_reacquired(g_cur, true, false, false),
            ReacquireDecision::KeepAndResumeSync
        );
        assert_eq!(
            t_run.on_worker_reacquired(g_old, false, false, false),
            ReacquireDecision::Ignore
        );
        assert_eq!(
            t_run.on_worker_reacquired(g_old, true, false, false),
            ReacquireDecision::ReleaseStale
        );
        assert_eq!(t_run.state(), FreezeState::Running);

        // Case 3: `mr.page` stolen mid-reacquire while `mr.worker` resolved -> release & stop.
        let mut t3 = FreezeTracker::new();
        assert_eq!(t3.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        let ResumeAction::ReacquireWorker { generation: gen3 } = t3.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert!(t3.on_page_stolen());
        assert!(!t3.on_page_stolen());
        assert_eq!(
            t3.on_worker_reacquired(gen3, true, true, false),
            ReacquireDecision::ReleaseAndStopTakenOver
        );
    }

    #[test]
    fn stopped_page_winning_worker_lock_on_resume_releases_it_immediately() {
        let mut tracker = FreezeTracker::new();
        assert_eq!(tracker.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        let ResumeAction::ReacquireWorker { generation } = tracker.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        // Shell stopped while `take(WORKER)` was in flight and `mr.worker` was won back:
        // must release `mr.worker` immediately without resuming sync or overwriting the
        // stopped/crash overlay.
        assert_eq!(
            tracker.on_worker_reacquired(generation, true, false, true),
            ReacquireDecision::ReleaseStale
        );
        assert_eq!(tracker.state(), FreezeState::TakenOver);

        // If `mr.worker` was not acquired while already stopped, simply ignore.
        let mut tracker2 = FreezeTracker::new();
        assert_eq!(tracker2.on_freeze(), FreezeAction::PauseAndReleaseWorker);
        let ResumeAction::ReacquireWorker { generation: gen2 } = tracker2.on_resume(false) else {
            panic!("expected ReacquireWorker");
        };
        assert_eq!(
            tracker2.on_worker_reacquired(gen2, false, false, true),
            ReacquireDecision::Ignore
        );
        assert_eq!(tracker2.state(), FreezeState::TakenOver);
    }

    #[test]
    fn bounded_wait_worker_outcome_transitions_cover_timeout_retry_and_loss() {
        assert_eq!(
            wait_worker_outcome(false, WaitResult::Held),
            WaitOutcome::StartShell
        );
        assert_eq!(
            wait_worker_outcome(false, WaitResult::TimedOut),
            WaitOutcome::TimedOutOfferRetry
        );
        assert_eq!(
            wait_worker_outcome(false, WaitResult::Failed),
            WaitOutcome::FailedStop
        );
        assert_eq!(
            wait_worker_outcome(true, WaitResult::Held),
            WaitOutcome::AlreadyLostRelease
        );
        assert_eq!(
            wait_worker_outcome(true, WaitResult::TimedOut),
            WaitOutcome::AlreadyLostNoLock
        );
    }

    #[test]
    fn peer_channel_protocol_roundtrips_validates_and_drives_two_tab_handoff() {
        let tab_a = format_tab_id([0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        let tab_b = format_tab_id([0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10]);
        assert!(is_valid_tab_id(&tab_a));
        assert!(!is_valid_tab_id("@alice:example.org"));
        assert!(!is_valid_tab_id("0123456789ABCDEF"));

        for msg in [
            PeerMsg::Probe(tab_a.clone()),
            PeerMsg::Alive(tab_a.clone()),
            PeerMsg::Steal(tab_b.clone()),
            PeerMsg::Stopping(tab_a.clone()),
            PeerMsg::Stopped(tab_a.clone()),
        ] {
            let encoded = msg.encode();
            assert_eq!(PeerMsg::parse(&encoded), Some(msg.clone()));
            let framed = encode_storage_frame(42, &msg);
            assert_eq!(parse_storage_frame(&framed), Some(msg));
        }

        // Malformed / hostile / oversized frames are rejected.
        for bad in [
            "",
            "probe:",
            "probe:@alice:evil.org",
            "unknown:0123456789abcdef",
            "probe:0123456789abcdef:extra",
            &"a".repeat(100),
        ] {
            assert_eq!(PeerMsg::parse(bad), None, "{bad:?}");
            assert_eq!(parse_storage_frame(bad), None, "{bad:?}");
        }

        // Self-echoes are ignored; sibling Probe -> ReplyAlive; sibling Steal -> YieldToStealer.
        assert_eq!(
            owner_reaction(&tab_a, false, &PeerMsg::Probe(tab_a.clone())),
            OwnerReaction::Ignore
        );
        assert_eq!(
            owner_reaction(&tab_a, false, &PeerMsg::Probe(tab_b.clone())),
            OwnerReaction::ReplyAlive
        );
        assert_eq!(
            owner_reaction(&tab_a, false, &PeerMsg::Steal(tab_b.clone())),
            OwnerReaction::YieldToStealer
        );
        assert_eq!(
            owner_reaction(&tab_a, true, &PeerMsg::Probe(tab_b.clone())),
            OwnerReaction::Ignore
        );

        // Stealer reacts to sibling Stopping -> Stopped and ignores self.
        assert_eq!(
            steal_reaction(&tab_b, &PeerMsg::Stopping(tab_a.clone())),
            StealReaction::PeerStopping
        );
        assert_eq!(
            steal_reaction(&tab_b, &PeerMsg::Stopped(tab_a.clone())),
            StealReaction::PeerStopped
        );
        assert_eq!(
            steal_reaction(&tab_b, &PeerMsg::Stopped(tab_b.clone())),
            StealReaction::Ignore
        );

        // Peer owner check detects takeover after unfreeze when mr.tab_owner changed.
        assert!(!peer_owner_stolen(&tab_a, Some(&tab_a)));
        assert!(peer_owner_stolen(&tab_a, Some(&tab_b)));

        // L1 heartbeat format/parse, fresh-owner probe, unacked-steal retry, and Nit 5 own-owner check.
        let hb_a = format_peer_owner(&tab_a, 100_000.0);
        assert_eq!(
            parse_peer_owner(&hb_a),
            Some((tab_a.as_str(), Some(100_000)))
        );
        assert!(is_own_peer_owner(&tab_a, Some(&hb_a)));
        assert!(!is_own_peer_owner(&tab_b, Some(&hb_a)));
        assert!(!peer_owner_stolen(&tab_a, Some(&hb_a)));
        assert!(peer_owner_stolen(&tab_b, Some(&hb_a)));

        // Fresh heartbeat from Tab A makes Tab B detect owner AND retry on unacked steal.
        assert!(has_fresh_peer_owner(&tab_b, Some(&hb_a), 105_000.0));
        assert!(peer_unacked_steal_should_retry(
            &tab_b,
            Some(&hb_a),
            110_000.0
        ));
        // Own heartbeat never blocks self.
        assert!(!has_fresh_peer_owner(&tab_a, Some(&hb_a), 105_000.0));
        // Stale heartbeat (> 10 s old) lets Tab B proceed cleanly.
        assert!(!has_fresh_peer_owner(&tab_b, Some(&hb_a), 110_001.0));
        assert!(!peer_unacked_steal_should_retry(
            &tab_b,
            Some(&hb_a),
            120_000.0
        ));
        // Corrupt/hostile mr.tab_owner values are rejected safely.
        assert_eq!(parse_peer_owner("@alice:evil.org:100"), None);
        assert_eq!(parse_peer_owner(&format!("{tab_a}:notanumber")), None);
        assert!(!has_fresh_peer_owner(&tab_b, Some("corrupt"), 100_000.0));

        // Before refreshing its own heartbeat, an owner strictly checks `mr.tab_owner`:
        // any entry naming another tab (fresh OR stale) refuses the write so a waking
        // ex-owner never overwrites a successor's entry.
        let hb_b_fresh = format_peer_owner(&tab_b, 200_000.0);
        let hb_b_stale = format_peer_owner(&tab_b, 1_000.0);
        assert!(peer_owner_stolen(&tab_a, Some(&hb_b_fresh)));
        assert!(peer_owner_stolen(&tab_a, Some(&hb_b_stale)));
        assert!(!peer_owner_stolen(&tab_b, Some(&hb_b_fresh)));
        assert!(!peer_owner_stolen(&tab_b, Some(&hb_b_stale)));
        let beat = |stored, written| heartbeat(&tab_a, stored, written, false);
        assert_eq!(beat(Some(&hb_b_fresh), true), Heartbeat::TakenOver);
        assert_eq!(beat(Some(&hb_b_stale), false), Heartbeat::TakenOver);
    }

    #[test]
    fn a_waking_tab_counts_as_taken_over_when_the_storage_names_nobody() {
        let own = format_tab_id([1; 8]);
        // The tab that took over was closed since, and took its entry along.
        assert!(peer_owner_stolen(&own, None));
        // Nor does an entry that names no tab prove anything.
        assert!(peer_owner_stolen(&own, Some("")));
        assert!(peer_owner_stolen(&own, Some("corrupt")));
        // Its own entry is there, however old: nobody took over.
        assert!(!peer_owner_stolen(
            &own,
            Some(&format_peer_owner(&own, 1.0))
        ));
    }

    #[test]
    fn a_heartbeat_is_not_written_again_once_its_entry_is_gone() {
        let own = format_tab_id([1; 8]);
        let entry = format_peer_owner(&own, 100_000.0);
        let beat = |stored, written| heartbeat(&own, stored, written, false);
        assert_eq!(beat(Some(&entry), true), Heartbeat::Write);
        assert_eq!(beat(None, true), Heartbeat::TakenOver);
        // A tab that could never write its entry (a full storage) goes on trying.
        assert_eq!(beat(None, false), Heartbeat::Write);
        assert_eq!(beat(Some("corrupt"), false), Heartbeat::Write);
    }

    /// A frozen tab's overdue timer, or another tab's question, can come before the page
    /// hears that it is awake. Whatever the storage names then, it writes nothing, answers
    /// nobody and does not stop by itself: its wake-up finds the storage as it was left.
    #[test]
    fn a_frozen_tab_leaves_the_entry_alone_until_it_knows_whose_the_session_is() {
        let own = format_tab_id([1; 8]);
        let ours = format_peer_owner(&own, 100_000.0);
        let theirs = format_peer_owner(&format_tab_id([2; 8]), 100_000.0);
        for stored in [None, Some("corrupt"), Some(ours.as_str()), Some(&theirs)] {
            for written in [false, true] {
                assert_eq!(heartbeat(&own, stored, written, true), Heartbeat::Skip);
            }
        }
        // The tab that took over was closed: this one, which never had an entry, must not
        // look like the owner to its own wake-up.
        assert!(peer_owner_stolen(&own, None));
    }

    #[test]
    fn a_first_start_with_nothing_stored_is_offered_no_other_tab() {
        let own = format_tab_id([1; 8]);
        assert!(!has_fresh_peer_owner(&own, None, 100_000.0));
        assert!(!peer_unacked_steal_should_retry(&own, None, 100_000.0));
    }
}
