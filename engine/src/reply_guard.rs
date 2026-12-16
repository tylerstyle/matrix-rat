//! Drop and panic guards for spawned request tasks and worker threads (`A4-6`).
//!
//! On native targets, ensures that a panic inside any one-shot background task or encoder
//! thread clears local busy state and delivers a failure reply to the UI instead of
//! leaving spinners or feature guards permanently wedged. On `wasm32` (`panic = "abort"`),
//! unwinding is unavailable and the browser panic hook writes the crash note, releases Web
//! Locks, and shows the stopped overlay instead.

use std::future::Future;
use std::time::Duration;

/// Backoff steps between respawns of a panicked long-lived worker background task (`A4-5`).
pub(crate) const TASK_RESTART_BACKOFFS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(30),
];

/// Steady healthy run time after which a supervised background task's panic restart
/// counter resets so isolated rare panics hours apart do not exhaust the budget (`L3`).
pub(crate) const TASK_STEADY_RESET: Duration = Duration::from_secs(5 * 60);

/// Outcome returned by [`SupervisedTask::step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SupervisedOutcome {
    /// The task is running, backing off, or exited normally.
    Active,
    /// The task panicked more times than its restart budget allowed and stopped for good.
    Exhausted,
}

/// Returns the backoff delay for 0-based `attempt`, clamping at the final step.
pub(crate) fn backoff_for(attempt: usize) -> Duration {
    TASK_RESTART_BACKOFFS
        .get(attempt)
        .copied()
        .unwrap_or(Duration::from_secs(30))
}

/// Runs a fallback closure on drop unless disarmed via [`Self::disarm`].
///
/// Use for local busy-set cleanup (which must run on normal completion, panic, and abort
/// alike) and for synchronous threads where unwinding drops stack locals directly.
pub(crate) struct ReplyOnDrop<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> ReplyOnDrop<F> {
    pub(crate) fn new(on_drop: F) -> Self {
        Self(Some(on_drop))
    }

    #[cfg_attr(
        target_family = "wasm",
        expect(dead_code, reason = "disarm is used by native OS worker threads")
    )]
    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl<F: FnOnce()> Drop for ReplyOnDrop<F> {
    fn drop(&mut self) {
        if let Some(on_drop) = self.0.take() {
            on_drop();
        }
    }
}

/// Runs `work` inside [`crate::crash::catch_unwind_future`] and invokes `on_panic` if
/// `work` panics.
///
/// - Normal completion: `work` sends its own reply and `on_panic` does not run.
/// - Explicit cancellation / abort: the future is dropped at `.await` without calling
///   `on_panic`, so cancelled downloads, archives, or replaced queries emit no spurious
///   failure toasts.
/// - Panic (native targets; `wasm32` uses `panic = "abort"` handled by the browser hook):
///   caught without writing to `WORKER_PANIC_SLOT`, logged with `task_label` only
///   (never payloads, IDs, or paths), and `work` is dropped completely before `on_panic`
///   runs (so any [`ReplyOnDrop`] busy guards inside `work` clear first).
pub(crate) async fn run_or_reply_on_panic<F, P>(task_label: &'static str, work: F, on_panic: P)
where
    F: Future<Output = ()>,
    P: FnOnce(),
{
    let panicked = {
        let fut = crate::crash::catch_unwind_future(work);
        fut.await.is_err()
    };
    if panicked {
        tracing::warn!(task = task_label, "request task panicked");
        on_panic();
    }
}

/// Runs a long-lived background task inside a [`crate::rt::JoinSet`], observing panics
/// when polled in a `select!` loop and respawning with bounded backoff (`A4-5`).
pub(crate) struct SupervisedTask<S> {
    label: &'static str,
    tasks: crate::rt::JoinSet<()>,
    restarts: usize,
    spawned_at: crate::time::Instant,
    steady_reset: Duration,
    restart_at: Option<crate::time::Instant>,
    exhausted: bool,
    backoffs: &'static [Duration],
    spawn_fn: S,
}

impl<S> SupervisedTask<S>
where
    S: FnMut(&mut crate::rt::JoinSet<()>, bool),
{
    pub(crate) fn new(label: &'static str, spawn_fn: S) -> Self {
        Self::with_backoffs(label, &TASK_RESTART_BACKOFFS, spawn_fn)
    }

    pub(crate) fn with_backoffs(
        label: &'static str,
        backoffs: &'static [Duration],
        spawn_fn: S,
    ) -> Self {
        Self::with_policy(label, backoffs, TASK_STEADY_RESET, spawn_fn)
    }

    pub(crate) fn with_policy(
        label: &'static str,
        backoffs: &'static [Duration],
        steady_reset: Duration,
        mut spawn_fn: S,
    ) -> Self {
        let mut tasks = crate::rt::JoinSet::new();
        spawn_fn(&mut tasks, false);
        Self {
            label,
            tasks,
            restarts: 0,
            spawned_at: crate::time::Instant::now(),
            steady_reset,
            restart_at: None,
            exhausted: false,
            backoffs,
            spawn_fn,
        }
    }

    /// Polls either the running task for exit/panic or the pending restart backoff timer.
    /// Parks forever once the task exits cleanly or exhausts its restart budget so it can
    /// sit directly inside `tokio::select!`. Returns [`SupervisedOutcome::Exhausted`] once
    /// when the task stops for good after exhausting its panic budget (`L3`).
    pub(crate) async fn step(&mut self) -> SupervisedOutcome {
        if self.exhausted {
            std::future::pending::<()>().await;
        }
        if let Some(at) = self.restart_at {
            crate::rt::sleep_until(at).await;
            self.restart_at = None;
            self.spawned_at = crate::time::Instant::now();
            (self.spawn_fn)(&mut self.tasks, true);
            return SupervisedOutcome::Active;
        }
        if self.tasks.is_empty() {
            std::future::pending::<()>().await;
        }
        if let Some(res) = self.tasks.join_next().await {
            match res {
                Err(err) if err.is_panic() => {
                    let now = crate::time::Instant::now();
                    if now.saturating_duration_since(self.spawned_at) >= self.steady_reset {
                        self.restarts = 0;
                    }
                    if let Some(&delay) = self.backoffs.get(self.restarts) {
                        self.restarts += 1;
                        tracing::warn!(
                            task = self.label,
                            restart = self.restarts,
                            delay_ms = delay.as_millis() as u64,
                            "background worker task panicked; scheduling restart"
                        );
                        self.restart_at = Some(now + delay);
                    } else {
                        tracing::error!(
                            task = self.label,
                            restarts = self.restarts,
                            "background worker task stopped after repeated panics"
                        );
                        self.exhausted = true;
                        return SupervisedOutcome::Exhausted;
                    }
                }
                Ok(()) | Err(_) => {
                    self.exhausted = true;
                }
            }
        }
        SupervisedOutcome::Active
    }

    pub(crate) fn abort_all(&mut self) {
        self.restart_at = None;
        self.exhausted = true;
        self.tasks.abort_all();
    }

    pub(crate) async fn shutdown(&mut self) {
        self.abort_all();
        while self.tasks.join_next().await.is_some() {}
    }

    #[cfg(test)]
    pub(crate) fn restarts(&self) -> usize {
        self.restarts
    }

    #[cfg(test)]
    pub(crate) fn is_exhausted(&self) -> bool {
        self.exhausted
    }
}

/// Outcome of one guarded background iteration (`run_guarded_step`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepOutcome {
    /// The step completed without panicking (panic counter reset to 0).
    Ok,
    /// The step panicked, was logged, and finished sleeping its backoff delay.
    Recovered,
    /// The step panicked after exhausting the restart backoff table; caller should stop.
    Exhausted,
}

/// Runs one background step inside [`crate::crash::catch_unwind_future`], resetting
/// `*panics = 0` on success and sleeping the next bounded backoff on panic (`A4-5`).
pub(crate) async fn run_guarded_step<F>(
    label: &'static str,
    panics: &mut usize,
    step: F,
) -> StepOutcome
where
    F: Future<Output = ()>,
{
    run_guarded_step_with(label, panics, &TASK_RESTART_BACKOFFS, step).await
}

pub(crate) async fn run_guarded_step_with<F>(
    label: &'static str,
    panics: &mut usize,
    backoffs: &[Duration],
    step: F,
) -> StepOutcome
where
    F: Future<Output = ()>,
{
    if crate::crash::catch_unwind_future(step).await.is_ok() {
        *panics = 0;
        return StepOutcome::Ok;
    }
    let Some(&delay) = backoffs.get(*panics) else {
        tracing::error!(
            task = label,
            panics = *panics,
            "background worker task stopped after repeated panics"
        );
        return StepOutcome::Exhausted;
    };
    *panics += 1;
    tracing::warn!(
        task = label,
        restart = *panics,
        delay_ms = delay.as_millis() as u64,
        "background worker task panicked; backing off"
    );
    crate::rt::sleep(delay).await;
    StepOutcome::Recovered
}

/// Runs a long-lived async loop created by `make_loop`, catching panics via
/// [`crate::crash::catch_unwind_future`] and restarting with bounded backoff (`A4-5`).
/// Returns when `make_loop` exits normally or once the restart budget is exhausted.
pub(crate) async fn supervise_background_loop<F, Fut>(label: &'static str, mut make_loop: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    supervise_background_loop_with(
        label,
        &TASK_RESTART_BACKOFFS,
        TASK_STEADY_RESET,
        move || make_loop(),
    )
    .await;
}

pub(crate) async fn supervise_background_loop_with<F, Fut>(
    label: &'static str,
    backoffs: &'static [Duration],
    steady_reset: Duration,
    mut make_loop: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut restarts = 0usize;
    loop {
        let started_at = crate::time::Instant::now();
        let panicked = {
            let fut = crate::crash::catch_unwind_future(make_loop());
            fut.await.is_err()
        };
        if !panicked {
            return;
        }
        if started_at.elapsed() >= steady_reset {
            restarts = 0;
        }
        let Some(&delay) = backoffs.get(restarts) else {
            tracing::error!(
                task = label,
                restarts,
                "background worker task stopped after repeated panics"
            );
            return;
        };
        restarts += 1;
        tracing::warn!(
            task = label,
            restart = restarts,
            delay_ms = delay.as_millis() as u64,
            "background worker task panicked; scheduling restart"
        );
        crate::rt::sleep(delay).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn reply_on_drop_fires_unless_disarmed() {
        let fired = Arc::new(AtomicBool::new(false));
        {
            let f = Arc::clone(&fired);
            let _guard = ReplyOnDrop::new(move || f.store(true, Ordering::SeqCst));
        }
        assert!(fired.load(Ordering::SeqCst));

        let fired = Arc::new(AtomicBool::new(false));
        {
            let f = Arc::clone(&fired);
            let mut guard = ReplyOnDrop::new(move || f.store(true, Ordering::SeqCst));
            guard.disarm();
        }
        assert!(!fired.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn run_or_reply_on_panic_drops_work_guards_before_panic_reply_and_stays_quiet_on_abort() {
        let busy = Arc::new(AtomicBool::new(true));
        let busy_cleared_before_reply = Arc::new(AtomicBool::new(false));

        let b1 = Arc::clone(&busy);
        let b2 = Arc::clone(&busy);
        let check = Arc::clone(&busy_cleared_before_reply);
        run_or_reply_on_panic(
            "test::panic",
            async move {
                let _guard = ReplyOnDrop::new(move || b1.store(false, Ordering::SeqCst));
                panic!("synthetic task panic");
            },
            move || {
                check.store(!b2.load(Ordering::SeqCst), Ordering::SeqCst);
            },
        )
        .await;
        assert!(!busy.load(Ordering::SeqCst));
        assert!(busy_cleared_before_reply.load(Ordering::SeqCst));

        // Explicit abort must clear the busy guard inside `work` without running `on_panic`.
        let busy = Arc::new(AtomicBool::new(true));
        let panicked_reply = Arc::new(AtomicBool::new(false));
        let b1 = Arc::clone(&busy);
        let p = Arc::clone(&panicked_reply);
        let handle = tokio::spawn(run_or_reply_on_panic(
            "test::abort",
            async move {
                let _guard = ReplyOnDrop::new(move || b1.store(false, Ordering::SeqCst));
                std::future::pending::<()>().await;
            },
            move || p.store(true, Ordering::SeqCst),
        ));
        tokio::task::yield_now().await;
        handle.abort();
        let _ = handle.await;
        assert!(!busy.load(Ordering::SeqCst));
        assert!(!panicked_reply.load(Ordering::SeqCst));
    }

    /// A4-5: `SupervisedTask` observes a background task panic, respawns with bounded
    /// backoff, passes `is_restart = true` so the respawned task can recover, and stops
    /// cleanly once its restart budget is exhausted.
    #[tokio::test]
    async fn supervised_task_restarts_on_panic_and_stops_when_budget_exhausted() {
        use std::sync::atomic::AtomicUsize;

        static FAST: [Duration; 2] = [Duration::from_millis(5), Duration::from_millis(5)];

        let runs = Arc::new(AtomicUsize::new(0));
        let recovered = Arc::new(AtomicBool::new(false));
        let runs_c = Arc::clone(&runs);
        let rec_c = Arc::clone(&recovered);

        let mut sup =
            SupervisedTask::with_backoffs("test::token_saver", &FAST, move |set, restart| {
                let n = runs_c.fetch_add(1, Ordering::SeqCst);
                let rec = Arc::clone(&rec_c);
                set.spawn(async move {
                    if n == 0 {
                        assert!(!restart);
                        panic!("synthetic token_saver panic");
                    }
                    assert!(restart);
                    rec.store(true, Ordering::SeqCst);
                });
            });

        // Step 1 observes panic and schedules backoff.
        sup.step().await;
        assert_eq!(sup.restarts(), 1);
        assert!(!sup.is_exhausted());

        // Step 2 sleeps the backoff and spawns run #2.
        sup.step().await;
        // Step 3 observes run #2 finishing cleanly.
        sup.step().await;
        assert!(recovered.load(Ordering::SeqCst));
        assert_eq!(runs.load(Ordering::SeqCst), 2);
        assert!(sup.is_exhausted());

        // Budget exhaustion: 3 consecutive panics against a 2-restart budget stops respawning.
        let attempts = Arc::new(AtomicUsize::new(0));
        let attempts_c = Arc::clone(&attempts);
        let mut looping = SupervisedTask::with_backoffs("test::exhaust", &FAST, move |set, _| {
            attempts_c.fetch_add(1, Ordering::SeqCst);
            set.spawn(async move {
                panic!("persistent panic");
            });
        });
        // Panic 1 -> backoff 1 -> spawn 2 -> panic 2 -> backoff 2 -> spawn 3 -> panic 3 -> exhausted.
        let mut outcomes = Vec::new();
        for _ in 0..5 {
            outcomes.push(looping.step().await);
        }
        assert_eq!(looping.restarts(), 2);
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        assert!(looping.is_exhausted());
        assert_eq!(outcomes.last(), Some(&SupervisedOutcome::Exhausted));
    }

    /// Pass 1 L3: running steadily past `steady_reset` resets the restart count so
    /// rare isolated panics do not permanently exhaust the budget, and
    /// `supervise_background_loop_with` recovers from panics cleanly.
    #[tokio::test]
    async fn supervised_task_resets_restarts_after_steady_run_and_background_loop_recovers() {
        use std::sync::atomic::AtomicUsize;

        static ONE_RETRY: [Duration; 1] = [Duration::from_millis(2)];

        // 1. SupervisedTask: 1-restart budget would exhaust on panic #2 without steady reset,
        //    but each run stays healthy longer than `steady_reset` (10 ms), so 3 panics all recover.
        let runs = Arc::new(AtomicUsize::new(0));
        let runs_c = Arc::clone(&runs);
        let mut sup = SupervisedTask::with_policy(
            "test::steady",
            &ONE_RETRY,
            Duration::from_millis(10),
            move |set, _| {
                let n = runs_c.fetch_add(1, Ordering::SeqCst);
                set.spawn(async move {
                    if n < 3 {
                        crate::rt::sleep(Duration::from_millis(15)).await;
                        panic!("isolated rare panic #{n}");
                    }
                });
            },
        );
        // 3 panics + 3 respawns + 1 clean exit = 7 steps, never Exhausted.
        for _ in 0..7 {
            assert_eq!(sup.step().await, SupervisedOutcome::Active);
        }
        assert_eq!(runs.load(Ordering::SeqCst), 4);

        // 2. supervise_background_loop_with: recovers after 2 panics and exits on normal return.
        let loop_runs = Arc::new(AtomicUsize::new(0));
        let loop_runs_c = Arc::clone(&loop_runs);
        supervise_background_loop_with(
            "test::bg_loop",
            &ONE_RETRY,
            Duration::from_millis(10),
            move || {
                let n = loop_runs_c.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 2 {
                        crate::rt::sleep(Duration::from_millis(15)).await;
                        panic!("bg loop panic #{n}");
                    }
                }
            },
        )
        .await;
        assert_eq!(loop_runs.load(Ordering::SeqCst), 3);

        // 3. run_guarded_step_with (shared by People, EmoteManager, IgnoreTracker, UnreadFlags):
        //    recovers from panic, resets counter after a clean step, and stops when exhausted.
        let mut panics = 0usize;
        assert_eq!(
            run_guarded_step_with("test::step", &mut panics, &ONE_RETRY, async {
                panic!("step panic 1");
            })
            .await,
            StepOutcome::Recovered
        );
        assert_eq!(panics, 1);
        assert_eq!(
            run_guarded_step_with("test::step", &mut panics, &ONE_RETRY, async {}).await,
            StepOutcome::Ok
        );
        assert_eq!(panics, 0, "clean step must reset consecutive panic counter");
        assert_eq!(
            run_guarded_step_with("test::step", &mut panics, &ONE_RETRY, async {
                panic!("step panic 2");
            })
            .await,
            StepOutcome::Recovered
        );
        assert_eq!(
            run_guarded_step_with("test::step", &mut panics, &ONE_RETRY, async {
                panic!("step panic 3");
            })
            .await,
            StepOutcome::Exhausted
        );
    }
}
