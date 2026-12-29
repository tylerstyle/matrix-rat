//! For tests that start real programs: which process it is, and what became of it.
//!
//! The programs are small shell scripts that write their process number into a file. The
//! tests look at that process in `/proc`, again and again until it is as they want it: a
//! fixed pause would be too short on a busy machine.

use std::path::Path;
use std::time::Duration;

use super::Holds;

/// How long is waited for what is sure to come. Long, for a machine that is busy: a test
/// that passes never waits that long.
pub(crate) const WAIT: Duration = Duration::from_secs(60);
/// How often is looked.
const LOOK_EVERY: Duration = Duration::from_millis(10);

/// The first line of a script that is to write its process number into the file `into`:
/// put there whole, so that nobody reads half a number.
pub(crate) fn notes_its_number(into: &Path) -> String {
    let into = into.display();
    format!("echo $$ > '{into}.new' && mv '{into}.new' '{into}'")
}

/// The lines of a script that is to wait until the file `go` is there.
pub(crate) fn waits_for(go: &Path) -> String {
    format!("while [ ! -e '{}' ]; do sleep 0.05; done", go.display())
}

/// Stops the app (Ctrl-Z) for longer than `time`, all that a program held by `holds` has,
/// and lets it go on. The program noted its number at `pid` and waits for the file `go`:
/// that comes while it is stopped, so it ends as soon as it is back.
pub(crate) async fn stop_for_longer_than(time: Duration, holds: &Holds, pid: &Path, go: &Path) {
    let pid = number(pid).await;
    holds.hold(true);
    assert!(
        becomes(pid, |state| state == Some('T')).await,
        "it stopped with the app"
    );
    std::fs::write(go, "").unwrap();
    tokio::time::sleep(time + Duration::from_millis(300)).await;
    holds.hold(false);
}

/// The number in the file at `path`, if it is there now.
pub(crate) fn noted(path: &Path) -> Option<libc::pid_t> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// The number in the file at `path`, once it is there.
pub(crate) async fn number(path: &Path) -> libc::pid_t {
    let wait = async {
        loop {
            if let Some(number) = noted(path) {
                return number;
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    };
    tokio::time::timeout(WAIT, wait)
        .await
        .expect("the program started")
}

/// The state letter of a process from `/proc/<pid>/stat` (`S`, `T`, `Z`, …), if it
/// is there.
fn state_of(pid: libc::pid_t) -> Option<char> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

/// Waits for `pid` to be in a state that `wanted` takes; false if it does not come to it.
pub(crate) async fn becomes(pid: libc::pid_t, wanted: impl Fn(Option<char>) -> bool) -> bool {
    let wait = async {
        while !wanted(state_of(pid)) {
            tokio::time::sleep(LOOK_EVERY).await;
        }
    };
    tokio::time::timeout(WAIT, wait).await.is_ok()
}

/// Whether a process runs: it is there and not a zombie waiting to be reaped.
pub(crate) fn alive(pid: libc::pid_t) -> bool {
    !over(state_of(pid))
}

/// Waits for `pid` to run no more: gone, or a zombie that is not this program's to reap.
pub(crate) async fn ended(pid: libc::pid_t) -> bool {
    becomes(pid, over).await
}

fn over(state: Option<char>) -> bool {
    matches!(state, None | Some('Z' | 'X'))
}

/// Whether no process has this number any more, not even a zombie: it was waited for.
pub(crate) fn reaped(pid: libc::pid_t) -> bool {
    state_of(pid).is_none()
}
