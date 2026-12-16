//! A program the app starts and watches: a sound playing or recording, ffmpeg converting
//! a video ([`crate::transcode`]), a program run for a message ([`crate::textcmd`]), the
//! summary command ([`crate::catchup`]) and the helpers that raise our window
//! ([`crate::focus`]). Each is in a process group of its own, which is killed as a
//! whole, and never outlives the app.
//!
//! It is killed, with everything it started, when its owner says so and when this is
//! dropped (the task was: the runtime shutting down, a panic that unwinds); the kernel
//! kills it when the app dies any other way (`PR_SET_PDEATHSIG`, on Linux).
//!
//! The terminal's Ctrl-Z does not reach a process group of its own: the programs that
//! should stop with the app are held by [`Holds`] (see [`hold_programs`]), and the
//! while the app was stopped does not count against their time ([`Holds::limit`]).

use std::io;
use std::process::ExitStatus;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::io::AsyncReadExt;

use crate::time::Instant;

/// How long the rest of a program's output is read for once it has ended: something it
/// started and left behind may hold the output open for as long as it likes.
pub(crate) const READ_GRACE: Duration = Duration::from_millis(500);

/// A started program, the leader of its own process group.
pub(crate) struct Group {
    /// Private: whoever waited for it behind this type's back would leave it sending
    /// signals to a number that may be another's by then.
    child: tokio::process::Child,
    /// Its process group, numbered as itself.
    group: libc::pid_t,
    /// It was waited for: its number may be another's from now on.
    reaped: bool,
    /// Where it is held while the app is stopped, and its place there.
    held: Option<(&'static Holds, u64)>,
}

impl Group {
    /// Starts `command` (its arguments and what it reads and writes are the caller's
    /// matter): no shell, in a process group of its own (the terminal's keys do not
    /// reach it, and it is killed with all it starts), and set to be killed by the
    /// kernel when this thread ends. The async threads live as long as the app does,
    /// so in effect: when the app does.
    pub fn spawn(mut command: std::process::Command) -> io::Result<Self> {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
        let parent = std::process::id() as libc::pid_t;
        // SAFETY: this runs in the new process between fork and exec, where only
        // async-signal-safe calls may be made: these are three system calls, and the
        // error built from the last one does not allocate.
        unsafe {
            command.pre_exec(move || {
                // Only Linux has it; elsewhere the group is still killed by its owner.
                #[cfg(target_os = "linux")]
                {
                    // All five arguments, as the call is declared to take them.
                    let (signal, none) = (libc::SIGKILL as libc::c_ulong, 0 as libc::c_ulong);
                    if libc::prctl(libc::PR_SET_PDEATHSIG, signal, none, none, none) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                }
                // The app may have ended before that was in place.
                if libc::getppid() != parent {
                    libc::_exit(1);
                }
                Ok(())
            });
        }
        let child = tokio::process::Command::from(command)
            .kill_on_drop(true)
            .spawn()?;
        // Never zero or less: a signal to "minus that" would go to this app's own
        // group, or to everything the user runs.
        let group = child
            .id()
            .and_then(|id| libc::pid_t::try_from(id).ok())
            .filter(|group| *group > 0)
            .ok_or_else(|| io::Error::other("the program has no process number"))?;
        Ok(Self {
            child,
            group,
            reaped: false,
            held: None,
        })
    }

    /// The number of the program, which is its group's. Its own only until it is
    /// waited for: whoever signals it by this number stops before ([`Group::wait`]).
    pub fn id(&self) -> libc::pid_t {
        self.group
    }

    /// Has the program, with all it starts, stop with the app (Ctrl-Z) and go on with
    /// it, by `holds`: at once if the app is stopped now. Until it is waited for.
    pub fn hold_with(&mut self, holds: &'static Holds) {
        if self.held.is_none() && !self.reaped {
            self.held = Some((holds, holds.add(self.group)));
        }
    }

    /// No longer held with the app. Called with nothing awaited between the wait and
    /// this (see [`Group::wait`]).
    fn unhold(&mut self) {
        if let Some((holds, key)) = self.held.take() {
            holds.remove(key);
        }
    }

    /// Sends `signal` to the program and all it started, unless it was waited for.
    pub fn signal(&self, signal: libc::c_int) {
        if !self.reaped {
            // SAFETY: a plain system call. While the group's leader is not waited for,
            // its number is not given to another process.
            unsafe { libc::kill(-self.group, signal) };
        }
    }

    /// Kills the program and all it started.
    pub fn kill(&self) {
        self.signal(libc::SIGKILL);
    }

    /// What the program reads, once.
    pub fn take_stdin(&mut self) -> Option<tokio::process::ChildStdin> {
        self.child.stdin.take()
    }

    /// What the program writes, once.
    pub fn take_stdout(&mut self) -> Option<tokio::process::ChildStdout> {
        self.child.stdout.take()
    }

    /// Waits for the program's end, however it ends, and kills whatever it started
    /// and left behind in its group. Safe to drop half-way and to call again.
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait().await;
        if status.is_ok() && !self.reaped {
            self.reaped = true;
            // At once, with nothing awaited in between. While anything is left in the
            // group its number stays taken; if nothing is, the number is free from
            // here on, and that it is given out again within this instant is as good
            // as impossible (numbers are handed out in a long round).
            self.unhold();
            // SAFETY: a plain system call.
            unsafe { libc::kill(-self.group, libc::SIGKILL) };
        }
        status
    }

    /// Kills the program with all it started and waits for it.
    pub async fn put_down(&mut self) {
        self.kill();
        let _ = self.wait().await;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // Dropped before its end (the task was): nothing of it stays.
        self.kill();
        self.unhold();
    }
}

/// Reads into `kept` until the end or until more than `max` bytes came: at most `max`
/// bytes are kept; whether there was more. What was read so far stays in `kept` if
/// this is given up.
pub(crate) async fn read_bounded(
    from: &mut tokio::process::ChildStdout,
    kept: &mut Vec<u8>,
    max: usize,
) -> bool {
    let mut buffer = [0u8; 8192];
    loop {
        match from.read(&mut buffer).await {
            Ok(0) | Err(_) => return false,
            Ok(count) => {
                let room = max.saturating_sub(kept.len());
                if count > room {
                    kept.extend_from_slice(&buffer[..room]);
                    return true;
                }
                kept.extend_from_slice(&buffer[..count]);
            }
        }
    }
}

/// The programs that stop with the app and go on with it (Ctrl-Z). In a process group
/// of their own, the terminal's stop does not reach them: without this they would go
/// on working while the app is stopped, and their time would run out meanwhile.
pub(crate) struct Holds {
    state: Mutex<HoldState>,
}

struct HoldState {
    /// The app is stopped.
    on: bool,
    /// Since when, while it is.
    since: Option<Instant>,
    /// How long it was stopped before `since`, in all.
    before: Duration,
    /// The process groups held, each under a key of its own. A group is here only
    /// while its leader is not waited for (until then its number is its own).
    groups: Vec<(u64, libc::pid_t)>,
    next: u64,
}

impl Holds {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(HoldState {
                on: false,
                since: None,
                before: Duration::ZERO,
                groups: Vec::new(),
                next: 0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HoldState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The app stops (`on`) or is back: so do the programs held here.
    pub fn hold(&self, on: bool) {
        let mut state = self.state();
        if state.on == on {
            return;
        }
        state.on = on;
        if on {
            state.since = Some(Instant::now());
        } else if let Some(since) = state.since.take() {
            state.before += since.elapsed();
        }
        let signal = if on { libc::SIGSTOP } else { libc::SIGCONT };
        for (_, group) in &state.groups {
            // SAFETY: a plain system call. The groups here are not waited for yet, so
            // their numbers are theirs; and above zero (`Group::spawn`), never this
            // app's own group or all of the user's.
            unsafe { libc::kill(-*group, signal) };
        }
    }

    fn add(&self, group: libc::pid_t) -> u64 {
        let mut state = self.state();
        let key = state.next;
        state.next += 1;
        state.groups.push((key, group));
        if state.on {
            // SAFETY: as in `hold`: the group's leader is not waited for yet.
            unsafe { libc::kill(-group, libc::SIGSTOP) };
        }
        key
    }

    fn remove(&self, key: u64) {
        self.state().groups.retain(|(held, _)| *held != key);
    }

    /// Whether the app is stopped at `now`, and how long it was stopped in all until
    /// then.
    fn stopped_at(&self, now: Instant) -> (bool, Duration) {
        let state = self.state();
        let current = state
            .since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        (state.on, state.before + current)
    }

    /// Ends once `time` has passed while the app was not stopped: a while the app was
    /// stopped (and with it the programs held here) is given back, and only that.
    pub async fn limit(&self, time: Duration) {
        let start = Instant::now();
        let (_, stopped_before) = self.stopped_at(start);
        loop {
            // One look at the clock for both: the app may have been stopped for longer
            // than all of `time`, and woken past every deadline.
            let now = Instant::now();
            let (on, stopped) = self.stopped_at(now);
            let left = time_left(
                time,
                now.saturating_duration_since(start),
                stopped.saturating_sub(stopped_before),
            );
            if !on && left.is_zero() {
                return;
            }
            // While the app is stopped its time does not run: looked at again shortly.
            // (Stopped by Ctrl-Z, this task is not run meanwhile at all.)
            let wait = if on { Duration::from_millis(10) } else { left };
            crate::rt::sleep(wait).await;
        }
    }
}

/// What is left of `time` once `elapsed` has passed, of which the app was `stopped`.
fn time_left(time: Duration, elapsed: Duration, stopped: Duration) -> Duration {
    time.saturating_sub(elapsed.saturating_sub(stopped))
}

/// The app's own: the programs run for a message and the summary command.
pub(crate) static PROGRAMS: Holds = Holds::new();

/// The app stops (`on`, Ctrl-Z) or is back: the programs run for a message and the
/// summary command stop with it and go on with it, and the while does not count
/// against their time.
pub fn hold_programs(on: bool) {
    PROGRAMS.hold(on);
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;

    use super::*;

    /// The state letter of a process from `/proc/<pid>/stat` (`S`, `T`, `Z`, …), if it
    /// is there.
    pub(crate) fn state_of(pid: libc::pid_t) -> Option<char> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        stat.rsplit_once(')')?.1.trim_start().chars().next()
    }

    /// Waits up to ten seconds for `pid` to be in a state that `wanted` takes.
    pub(crate) async fn becomes(pid: libc::pid_t, wanted: impl Fn(Option<char>) -> bool) -> bool {
        let wait = async {
            while !wanted(state_of(pid)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .is_ok()
    }

    /// Whether no process has this number any more, not even a zombie.
    pub(crate) fn reaped(pid: libc::pid_t) -> bool {
        !Path::new(&format!("/proc/{pid}")).exists()
    }

    fn sleeper() -> Group {
        let mut command = std::process::Command::new("sleep");
        command.arg("30");
        Group::spawn(command).unwrap()
    }

    #[tokio::test]
    async fn a_held_program_stops_with_the_app_and_goes_on_with_it() {
        static OWN: Holds = Holds::new();
        let mut program = sleeper();
        let pid = program.id();
        program.hold_with(&OWN);
        OWN.hold(true);
        assert!(becomes(pid, |state| state == Some('T')).await, "stopped");
        // One started while the app is stopped stops at once.
        let mut late = sleeper();
        late.hold_with(&OWN);
        assert!(becomes(late.id(), |state| state == Some('T')).await);
        OWN.hold(false);
        assert!(becomes(pid, |state| state == Some('S')).await, "going on");
        assert!(becomes(late.id(), |state| state == Some('S')).await);
        // Waited for, it is held no longer: its number may be another's.
        program.put_down().await;
        late.put_down().await;
        assert!(OWN.state().groups.is_empty());
        assert!(reaped(pid));
    }

    #[tokio::test]
    async fn a_dropped_program_is_held_no_longer() {
        static OWN: Holds = Holds::new();
        let mut program = sleeper();
        program.hold_with(&OWN);
        assert_eq!(OWN.state().groups.len(), 1);
        drop(program);
        assert!(OWN.state().groups.is_empty());
    }

    #[tokio::test]
    async fn the_while_the_app_was_stopped_does_not_count_against_the_time() {
        static OWN: Holds = Holds::new();
        let started = Instant::now();
        let limit = tokio::spawn(OWN.limit(Duration::from_millis(300)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        OWN.hold(true);
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(!limit.is_finished(), "not while the app is stopped");
        OWN.hold(false);
        limit.await.unwrap();
        // 100 ms before, 600 stopped, then the 200 that were left.
        assert!(
            started.elapsed() >= Duration::from_millis(850),
            "{:?}",
            started.elapsed()
        );
        // Without a stop, the time is the time.
        let started = Instant::now();
        OWN.limit(Duration::from_millis(100)).await;
        assert!(started.elapsed() < Duration::from_millis(600));
    }

    /// Review M1: a stop longer than the whole time (Ctrl-Z for the night) gives back
    /// the stop, and only that. On Ctrl-Z the whole app stops, its timers too: here the
    /// runtime's one thread is held, so the limit's sleep cannot end meanwhile and
    /// wakes past its deadline. Before, the limit then slept as long again as the stop
    /// (here 1200 ms more, instead of the 200 that were left).
    #[tokio::test]
    async fn a_stop_longer_than_the_time_gives_back_the_stop_and_no_more() {
        static OWN: Holds = Holds::new();
        let limit = tokio::spawn(async {
            OWN.limit(Duration::from_millis(300)).await;
            Instant::now()
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        OWN.hold(true);
        std::thread::sleep(Duration::from_millis(1200));
        OWN.hold(false);
        let back = Instant::now();
        let after = limit.await.unwrap().saturating_duration_since(back);
        assert!(after >= Duration::from_millis(100), "{after:?}");
        assert!(after < Duration::from_millis(700), "{after:?}");
    }

    #[test]
    fn what_is_left_of_the_time_counts_only_while_the_app_ran() {
        let ms = Duration::from_millis;
        assert_eq!(time_left(ms(60_000), ms(10_000), ms(0)), ms(50_000));
        // Stopped for ten minutes after ten seconds: fifty seconds are left.
        assert_eq!(time_left(ms(60_000), ms(610_000), ms(600_000)), ms(50_000));
        assert_eq!(time_left(ms(60_000), ms(70_000), ms(0)), ms(0));
        assert_eq!(time_left(ms(60_000), ms(0), ms(5)), ms(60_000));
    }
}
