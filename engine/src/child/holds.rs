//! Stopping with the app: the programs that Ctrl-Z stops with it, and the time they have.
//!
//! The terminal's Ctrl-Z stops the app's own process group, and each program is in one of
//! its own ([`super::Group`]). Without this it would work on while the app is stopped,
//! and its time would run out meanwhile. So every program is entered here when it starts,
//! and the app says once that it stops ([`hold_programs`]).
//!
//! There are two kinds of time, and they differ in what a stop gives back:
//!
//! - [`Limit`]: how long a program may take in all. Only the while of the stop is given
//!   back; counted anew from the return, it could run for up to twice its time.
//! - [`Stall`]: how long it may go without a sign that it gets further. That counts from
//!   the last sign, and the app's return is one: stopped, the program could give none.

use std::sync::Mutex;
use std::time::Duration;

use crate::locks::lock_or_recover;
use crate::time::Instant;

/// How often a time that is over is looked at again while the app is stopped.
/// (Stopped by Ctrl-Z, the task that waits is not run meanwhile at all.)
const LOOK_AGAIN: Duration = Duration::from_millis(10);

/// The app's own: every program it starts, unless a test has its own.
pub(crate) static PROGRAMS: Holds = Holds::new();

/// The app stops (`on`, Ctrl-Z) or is back: all programs it started stop with it and go
/// on with it, and the while does not count against their time.
pub(crate) fn hold_programs(on: bool) {
    PROGRAMS.hold(on);
}

/// The programs that stop with the app and go on with it.
pub(crate) struct Holds {
    state: Mutex<State>,
}

struct State {
    /// The app is stopped, since then.
    since: Option<Instant>,
    /// How long it was stopped before `since`, in all.
    before: Duration,
    /// When it was back last.
    back: Option<Instant>,
    /// The process groups held, each under a key of its own. A group is here only
    /// while its leader is not waited for (until then its number is its own).
    groups: Vec<(u64, libc::pid_t)>,
    next: u64,
}

impl Holds {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                since: None,
                before: Duration::ZERO,
                back: None,
                groups: Vec::new(),
                next: 0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        lock_or_recover(&self.state)
    }

    /// The app stops (`on`) or is back: so do the programs held here.
    pub fn hold(&self, on: bool) {
        let mut state = self.state();
        if state.since.is_some() == on {
            return;
        }
        if on {
            state.since = Some(Instant::now());
        } else if let Some(since) = state.since.take() {
            let now = Instant::now();
            state.before += now.saturating_duration_since(since);
            state.back = Some(now);
        }
        let signal = if on { libc::SIGSTOP } else { libc::SIGCONT };
        for (_, group) in &state.groups {
            // SAFETY: a plain system call. The groups here are not waited for yet, so
            // their numbers are theirs; and above zero (`Group::spawn`), never this
            // app's own group or all of the user's.
            unsafe { libc::kill(-*group, signal) };
        }
    }

    /// Enters the process group of a program that was started now, and stops it at once
    /// if the app is stopped. Gives the key to take it out with.
    pub(super) fn add(&self, group: libc::pid_t) -> u64 {
        let mut state = self.state();
        let key = state.next;
        state.next += 1;
        state.groups.push((key, group));
        if state.since.is_some() {
            // SAFETY: as in `hold`: the group's leader is not waited for yet.
            unsafe { libc::kill(-group, libc::SIGSTOP) };
        }
        key
    }

    /// Takes a group out, if it is still here.
    pub(super) fn remove(&self, key: u64) {
        self.state().groups.retain(|(held, _)| *held != key);
    }

    /// How many programs are held here.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.state().groups.len()
    }

    /// From now on, a program held here may take `time` in all.
    pub fn limit(&'static self, time: Duration) -> Limit {
        let state = self.state();
        // Under the lock: were the app back between the two, a while after `from` would
        // count as one before it.
        let from = Instant::now();
        Limit {
            holds: self,
            time,
            from,
            stopped: state.stopped_until(from),
        }
    }

    /// From now on, a program held here may go `time` without a sign that it gets
    /// further.
    pub fn stall(&'static self, time: Duration) -> Stall {
        Stall {
            holds: self,
            time,
            last: Instant::now(),
        }
    }

    /// Ends once `left` says that no time is left, and not while the app is stopped.
    async fn until_none_is(&self, left: impl Fn(&State, Instant) -> Duration) {
        loop {
            let wait = {
                let state = self.state();
                // One look at the clock for both: the app may have been stopped for longer
                // than all of the time, and woken past every deadline.
                let left = left(&state, Instant::now());
                if state.since.is_some() {
                    LOOK_AGAIN
                } else if left.is_zero() {
                    return;
                } else {
                    left
                }
            };
            crate::rt::sleep(wait).await;
        }
    }
}

impl State {
    /// How long the app was stopped in all until `now`.
    fn stopped_until(&self, now: Instant) -> Duration {
        let current = self
            .since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        self.before + current
    }
}

/// How long a program may take in all, a while the app was stopped not counted.
#[derive(Clone, Copy)]
pub(crate) struct Limit {
    holds: &'static Holds,
    time: Duration,
    /// Since when the time runs.
    from: Instant,
    /// How long the app had been stopped by then, in all.
    stopped: Duration,
}

impl Limit {
    /// What holds the programs this time is for.
    pub fn holds(&self) -> &'static Holds {
        self.holds
    }

    /// Ends once the time is over.
    pub async fn over(&self) {
        self.holds
            .until_none_is(|state, now| self.left(state, now))
            .await;
    }

    fn left(&self, state: &State, now: Instant) -> Duration {
        let passed = now.saturating_duration_since(self.from);
        let stopped = state.stopped_until(now).saturating_sub(self.stopped);
        self.time.saturating_sub(passed.saturating_sub(stopped))
    }
}

/// How long a program may go without a sign that it gets further, counted from the last
/// one or from the app's return, whichever is later.
pub(crate) struct Stall {
    holds: &'static Holds,
    time: Duration,
    /// The last sign.
    last: Instant,
}

impl Stall {
    /// The program got further: the whole time again from now.
    pub fn renew(&mut self) {
        self.last = Instant::now();
    }

    /// Ends once the time is over.
    pub async fn over(&self) {
        self.holds
            .until_none_is(|state, now| self.left(state, now))
            .await;
    }

    fn left(&self, state: &State, now: Instant) -> Duration {
        let last = state.back.map_or(self.last, |back| back.max(self.last));
        self.time
            .saturating_sub(now.saturating_duration_since(last))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use crate::child::testing::becomes;

    const SECOND: Duration = Duration::from_secs(1);

    /// What is left of a time at some moment is worked out here with moments that are
    /// made up: a busy machine cannot move them.
    #[test]
    fn a_time_in_all_gets_the_stop_back_and_no_more() {
        static OWN: Holds = Holds::new();
        let from = Instant::now();
        let limit = Limit {
            holds: &OWN,
            time: 60 * SECOND,
            from,
            // The app had been stopped before: that is none of this program's.
            stopped: 5 * SECOND,
        };
        let state = |since: Option<Instant>, before| State {
            since,
            before,
            back: None,
            groups: Vec::new(),
            next: 0,
        };
        let never = state(None, 5 * SECOND);
        assert_eq!(limit.left(&never, from), 60 * SECOND);
        assert_eq!(limit.left(&never, from + 10 * SECOND), 50 * SECOND);
        assert_eq!(limit.left(&never, from + 70 * SECOND), Duration::ZERO);
        // Stopped for ten minutes (more than all of its time) after ten seconds: fifty
        // are left, while it is stopped and on the return.
        let stopped = state(Some(from + 10 * SECOND), 5 * SECOND);
        assert_eq!(limit.left(&stopped, from + 610 * SECOND), 50 * SECOND);
        let back = state(None, 605 * SECOND);
        assert_eq!(limit.left(&back, from + 610 * SECOND), 50 * SECOND);
        assert_eq!(limit.left(&back, from + 660 * SECOND), Duration::ZERO);
    }

    #[test]
    fn a_time_without_a_sign_starts_anew_with_each_sign_and_with_the_return() {
        static OWN: Holds = Holds::new();
        let last = Instant::now();
        let stall = Stall {
            holds: &OWN,
            time: 10 * SECOND,
            last,
        };
        let state = |back| State {
            since: None,
            before: Duration::ZERO,
            back,
            groups: Vec::new(),
            next: 0,
        };
        let never = state(None);
        assert_eq!(stall.left(&never, last + 4 * SECOND), 6 * SECOND);
        assert_eq!(stall.left(&never, last + 10 * SECOND), Duration::ZERO);
        // Back after a stop: the whole time from then, and that has an end too.
        let back = state(Some(last + 100 * SECOND));
        assert_eq!(stall.left(&back, last + 100 * SECOND), 10 * SECOND);
        assert_eq!(stall.left(&back, last + 109 * SECOND), SECOND);
        assert_eq!(stall.left(&back, last + 110 * SECOND), Duration::ZERO);
        // A stop before the last sign gives nothing.
        let earlier = state(Some(last));
        assert_eq!(stall.left(&earlier, last + 10 * SECOND), Duration::ZERO);
        // A sign.
        let mut stall = stall;
        stall.renew();
        assert!(stall.last >= last);
    }

    /// The app comes back just as a time is given: the time starts after that, and not
    /// before with the stop counted as over. (Threads have numbers of their own on Linux.)
    #[cfg(target_os = "linux")]
    #[test]
    fn a_time_given_as_the_app_comes_back_starts_after_that() {
        static OWN: Holds = Holds::new();
        OWN.hold(true);
        let mut state = OWN.state();
        let (tell, told) = std::sync::mpsc::channel();
        let given = std::thread::spawn(move || {
            // SAFETY: a plain system call.
            tell.send(unsafe { libc::gettid() }).unwrap();
            OWN.limit(60 * SECOND)
        });
        // It waits for the state, which is held here.
        let thread = told.recv().unwrap();
        let waits = becomes(thread, |state| state == Some('S'));
        assert!(tokio::runtime::Runtime::new().unwrap().block_on(waits));
        // As `hold(false)` does.
        let back = Instant::now();
        let since = state.since.take().unwrap();
        state.before += back.saturating_duration_since(since);
        state.back = Some(back);
        drop(state);
        let limit = given.join().unwrap();
        assert!(limit.from >= back);
        let state = OWN.state();
        assert_eq!(limit.left(&state, limit.from + 10 * SECOND), 50 * SECOND);
    }

    /// The waits themselves: neither ends while the app is stopped, however long past its
    /// time, and both end once it is back.
    #[tokio::test]
    async fn no_time_is_over_while_the_app_is_stopped() {
        static OWN: Holds = Holds::new();
        OWN.hold(true);
        // Stopped twice over is stopped once.
        OWN.hold(true);
        let time = Duration::from_millis(50);
        let limit = OWN.limit(time);
        let stall = OWN.stall(time);
        let in_all = tokio::spawn(async move { limit.over().await });
        let without_a_sign = tokio::spawn(async move { stall.over().await });
        tokio::time::sleep(6 * time).await;
        assert!(!in_all.is_finished() && !without_a_sign.is_finished());
        OWN.hold(false);
        in_all.await.unwrap();
        without_a_sign.await.unwrap();
    }

    /// A stop that is longer than the whole time (Ctrl-Z for the night) and is over before
    /// the task that waits is run again, as it is with the real one.
    #[tokio::test]
    async fn a_time_that_ran_out_during_the_stop_goes_on_with_what_was_left() {
        static OWN: Holds = Holds::new();
        let time = Duration::from_millis(200);
        let limit = OWN.limit(time);
        let waited = tokio::spawn(async move {
            limit.over().await;
            Instant::now()
        });
        tokio::task::yield_now().await;
        // This test has one thread: nothing else runs while it is held.
        OWN.hold(true);
        std::thread::sleep(2 * time);
        OWN.hold(false);
        let back = Instant::now();
        let left = limit.left(&OWN.state(), back);
        let ended = waited.await.unwrap();
        assert!(ended.saturating_duration_since(back) >= left);
    }
}
