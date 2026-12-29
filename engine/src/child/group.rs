//! Starting a program and ending it: each in a process group of its own, which is killed
//! as a whole, and never outlives the app.
//!
//! It is killed, with everything it started, when its owner says so and when this is
//! dropped (the task was: the runtime shutting down, a panic that unwinds); the kernel
//! kills it when the app dies any other way (`PR_SET_PDEATHSIG`, on Linux). The
//! terminal's Ctrl-Z does not reach a group of its own: from its start until it is waited
//! for it is held by a [`Holds`], which stops it with the app.

use std::io;
use std::process::ExitStatus;

use super::holds::{Holds, PROGRAMS};

/// Makes `command` start in a process group of its own (the terminal's keys do not reach
/// it, and it can be killed with all it starts), and on Linux be killed by the kernel when
/// the thread that started it ends.
pub(crate) fn in_a_group_of_its_own(command: &mut std::process::Command) {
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
}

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
    holds: &'static Holds,
    held: u64,
}

impl Group {
    /// Starts `command` (its arguments and what it reads and writes are the caller's
    /// matter): no shell, [`in_a_group_of_its_own`], and held with the app from now on.
    /// The kernel kills it when this thread ends: the async threads live as long as the
    /// app does, so in effect when the app does.
    pub fn spawn(command: std::process::Command) -> io::Result<Self> {
        Self::spawn_held_by(command, &PROGRAMS)
    }

    /// [`Group::spawn`], held by `holds` (a test's own).
    pub fn spawn_held_by(
        mut command: std::process::Command,
        holds: &'static Holds,
    ) -> io::Result<Self> {
        in_a_group_of_its_own(&mut command);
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
            holds,
            held: holds.add(group),
        })
    }

    /// The number of the program, which is its group's.
    #[cfg(test)]
    pub fn id(&self) -> libc::pid_t {
        self.group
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
            self.holds.remove(self.held);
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
        self.holds.remove(self.held);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::child::testing::{becomes, ended, reaped};

    fn sleeper(holds: &'static Holds) -> Group {
        let mut command = std::process::Command::new("sleep");
        command.arg("60");
        Group::spawn_held_by(command, holds).unwrap()
    }

    #[tokio::test]
    async fn a_program_stops_with_the_app_and_goes_on_with_it() {
        static OWN: Holds = Holds::new();
        let mut program = sleeper(&OWN);
        let pid = program.id();
        OWN.hold(true);
        assert!(becomes(pid, |state| state == Some('T')).await, "stopped");
        // One started while the app is stopped stops at once.
        let mut late = sleeper(&OWN);
        assert!(becomes(late.id(), |state| state == Some('T')).await);
        OWN.hold(false);
        assert!(becomes(pid, |state| state == Some('S')).await, "going on");
        assert!(becomes(late.id(), |state| state == Some('S')).await);
        // Waited for, it is held no longer: its number may be another's.
        program.put_down().await;
        late.put_down().await;
        assert_eq!(OWN.len(), 0);
        assert!(reaped(pid));
    }

    /// A stopped program is put down as any other: it does not wait for the app's return.
    #[tokio::test]
    async fn a_dropped_program_is_killed_and_held_no_longer() {
        static OWN: Holds = Holds::new();
        for stopped in [false, true] {
            OWN.hold(stopped);
            let program = sleeper(&OWN);
            let pid = program.id();
            assert_eq!(OWN.len(), 1);
            drop(program);
            assert_eq!(OWN.len(), 0);
            assert!(ended(pid).await, "stopped: {stopped}");
        }
    }

    // Only Linux ends a program with the thread that started it.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_kernel_kills_a_program_when_the_thread_that_started_it_ends() {
        static OWN: Holds = Holds::new();
        let runtime = tokio::runtime::Handle::current();
        let pid = std::thread::spawn(move || {
            let _inside = runtime.enter();
            let program = sleeper(&OWN);
            let pid = program.id();
            // Neither killed nor waited for here: only the kernel can end it now.
            std::mem::forget(program);
            pid
        })
        .join()
        .unwrap();
        let wait = async {
            loop {
                let mut status = 0;
                // SAFETY: a plain system call with a valid pointer.
                match unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } {
                    0 => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
                    found => return (found, status),
                }
            }
        };
        let (found, status) = tokio::time::timeout(crate::child::testing::WAIT, wait)
            .await
            .expect("it ended");
        assert_eq!(found, pid);
        assert!(libc::WIFSIGNALED(status));
        assert_eq!(libc::WTERMSIG(status), libc::SIGKILL);
    }
}
