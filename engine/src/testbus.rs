//! For tests that need a message bus of their own.
//!
//! `dbus-daemon --session` reads the session's service files, so a name nobody on the
//! bus owns can be answered by starting the real program for it: asking a test's own
//! bus for `org.freedesktop.secrets` would start the desktop's keyring, which then asks
//! the person at the screen to unlock it. A bus started with this configuration knows
//! no service files and starts nothing.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use crate::notify::tests::TempDir;

const CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

/// A message bus for one test, which starts no services. It ends with this value, or
/// with the thread that started it if that comes first.
pub struct TestBus {
    daemon: Child,
    pub address: String,
    /// Its configuration and its socket. (Behind the daemon: removed once that ended.)
    _dir: TempDir,
}

impl TestBus {
    /// `name` tells its folder from those of other tests. `None` where there is no
    /// `dbus-daemon` to run.
    ///
    /// To be called by the test itself, as the body of a `#[tokio::test]` does, not by a
    /// thread or a task it starts: the kernel ends the bus with the thread that called
    /// this. That is what ends it when no `Drop` runs any more. A test program does not
    /// always get to the end of its tests: it is interrupted or killed, or what it
    /// writes to is closed (the caller of a run is stopped), and then the test harness
    /// leaves at once, in the middle of the tests that still run. The daemons of those
    /// stayed for good, and with them whatever they had inherited.
    pub fn start(name: &str) -> Option<Self> {
        let dir = TempDir::new(name);
        let config = dir.0.join("conf");
        std::fs::write(&config, CONFIG).expect("the bus configuration can be written");
        let mut command = Command::new("dbus-daemon");
        command
            // Not `--session`: that could start the desktop's own services.
            .arg(format!("--config-file={}", config.display()))
            .arg("--nofork")
            .arg("--print-address")
            .arg(format!(
                "--address=unix:path={}",
                dir.0.join("bus").display()
            ))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        crate::clipboard::in_a_group_of_its_own(&mut command);
        let mut bus = Self {
            daemon: command.spawn().ok()?,
            address: String::new(),
            _dir: dir,
        };
        let mut address = String::new();
        BufReader::new(bus.daemon.stdout.take()?)
            .read_line(&mut address)
            .ok()?;
        bus.address = address.trim().to_owned();
        (!bus.address.is_empty()).then_some(bus)
    }

    /// The number of its daemon.
    pub fn pid(&self) -> libc::pid_t {
        libc::pid_t::try_from(self.daemon.id()).expect("a process number")
    }
}

impl Drop for TestBus {
    fn drop(&mut self) {
        let _ = self.daemon.kill();
        let _ = self.daemon.wait();
    }
}

// Only Linux ends a program with the thread that started it.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::Duration;

    use super::*;

    const HELD: &str = "MATRIX_RAT_TEST_HELD_BUS";

    /// Whether process `pid` is gone within ten seconds (or a zombie, which is not ours
    /// to wait for).
    async fn gone(pid: libc::pid_t) -> bool {
        crate::audio::becomes(pid, |state| matches!(state, None | Some('Z' | 'X'))).await
    }

    /// A test program that is killed in the middle of a test takes the test's bus with
    /// it, also one that is stopped, as `a_bus_that_stops_reading_is_given_up_on` does.
    /// Before, the bus stayed until the machine was restarted.
    #[tokio::test]
    async fn a_bus_ends_with_a_test_program_that_is_killed() {
        if TestBus::start("held-try").is_none() {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        }
        let dir = TempDir::new("held-bus");
        let number = dir.0.join("pid");
        let mut program = Command::new(std::env::current_exe().unwrap());
        program
            .args([
                "--exact",
                "testbus::tests::hold_a_stopped_bus",
                "--ignored",
                "--test-threads=1",
                "--quiet",
            ])
            .env(HELD, &number)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::clipboard::in_a_group_of_its_own(&mut program);
        let mut program = program.spawn().unwrap();
        let started = crate::time::Instant::now();
        let bus: Option<(libc::pid_t, String)> = loop {
            let read = std::fs::read_to_string(&number).ok();
            let line = read.as_deref().and_then(|text| text.strip_suffix('\n'));
            if let Some((pid, folder)) = line.and_then(|line| line.split_once(' ')) {
                break Some((pid.parse().unwrap(), folder.to_owned()));
            }
            if started.elapsed() > Duration::from_secs(20) {
                break None;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let stopped = match &bus {
            Some((pid, _)) => crate::audio::becomes(*pid, |state| state == Some('T')).await,
            None => false,
        };
        program.kill().unwrap();
        program.wait().unwrap();
        let (bus, folder) = bus.expect("the other test program holds a bus");
        let ended = gone(bus).await;
        // Killed, it could not remove this itself.
        let _ = std::fs::remove_dir_all(folder);
        if !ended {
            // SAFETY: a plain system call, to the daemon started for this test.
            unsafe { libc::kill(bus, libc::SIGKILL) };
        }
        assert!(stopped, "it was stopped");
        assert!(ended, "it ended with the test program");
    }

    /// The other half of `a_bus_ends_with_a_test_program_that_is_killed`; does nothing
    /// when run on its own.
    #[test]
    #[ignore = "run by a_bus_ends_with_a_test_program_that_is_killed, which kills it"]
    fn hold_a_stopped_bus() {
        let Some(number) = std::env::var_os(HELD) else {
            return;
        };
        let bus = TestBus::start("held").unwrap();
        // SAFETY: a plain system call, to the test's own bus daemon.
        unsafe { libc::kill(bus.pid(), libc::SIGSTOP) };
        let line = format!("{} {}\n", bus.pid(), bus._dir.0.display());
        std::fs::write(number, line).unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    /// A bus that nobody drops (kept somewhere, or let go of) does not outlive the
    /// thread of its test.
    #[tokio::test]
    async fn a_bus_never_dropped_ends_with_the_thread_of_its_test() {
        let started = std::thread::spawn(|| {
            let bus = TestBus::start("forgotten")?;
            let left = (bus.pid(), bus._dir.0.clone());
            std::mem::forget(bus);
            Some(left)
        });
        let Some((pid, folder)) = started.join().unwrap() else {
            eprintln!("no dbus-daemon to run: not tested");
            return;
        };
        // Nobody waits for it: it stays a zombie until the test program ends.
        let ended = gone(pid).await;
        let _ = std::fs::remove_dir_all(folder);
        if !ended {
            // SAFETY: a plain system call, to the daemon started for this test.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
        assert!(ended, "it ended with the thread");
    }
}
