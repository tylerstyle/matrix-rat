//! Brings the terminal window matrix-rat runs in to the front, after a click on a
//! desktop notification.
//!
//! A program inside a terminal does not own a window, so it cannot raise one itself;
//! only the compositor can, and each has its own way. What is tried, in this order:
//!
//! 1. the user's own command (`notification_click_command` in the config file), for
//!    any desktop;
//! 2. niri, which lists its windows with the process they belong to: the window of
//!    the terminal we descend from is focused.
//!
//! Everything here is best effort and runs off the UI thread, in a task of its own: a
//! desktop without a way simply keeps the window where it is, and the room is opened
//! all the same. One raise runs at a time; a click meanwhile adds nothing. The helpers
//! run as the app's other programs do ([`Group`]): in a process group of their own,
//! killed with all they started when they take too long, and with the app.

use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::audio::{Group, READ_GRACE, read_bounded};

/// The longest a helper program may take before it is given up on.
const PATIENCE: Duration = Duration::from_secs(3);
/// The most of a helper's answer that is read: the lists we read are small, and a
/// program that writes without end is cut off.
const MAX_ANSWER: usize = 4 * 1024 * 1024;

/// A window is being raised. A click that comes meanwhile would raise the same window:
/// it starts nothing, so that clicks never pile up helpers.
static RAISING: AtomicBool = AtomicBool::new(false);

/// Asks the desktop to show our window. Returns at once; the helpers run in a task on
/// the app's runtime.
pub fn raise_window(command: &str) {
    let command = command.trim().to_owned();
    // A notification clicked on this desktop is about a window on this desktop;
    // over SSH the terminal is somewhere else.
    if command.is_empty()
        && (crate::portal::in_ssh_session() || std::env::var_os("NIRI_SOCKET").is_none())
    {
        return;
    }
    if RAISING.swap(true, Ordering::AcqRel) {
        tracing::debug!("a window is being raised already");
        return;
    }
    crate::rt::spawn(async move {
        /// Lets the next click raise again, however the task ends (dropped with the
        /// runtime too).
        struct Raised;
        impl Drop for Raised {
            fn drop(&mut self) {
                RAISING.store(false, Ordering::Release);
            }
        }
        let _raised = Raised;
        if command.is_empty() {
            raise_in_niri().await;
        } else {
            run_user_command(&command).await;
        }
    });
}

/// Runs a program to its end or until `patience` runs out, and returns what it wrote
/// (if `capture`; else nothing) if it succeeded. Nothing of ours is passed to it on
/// standard input. The end of the program counts, not the end of its output: what it
/// started and left behind is killed with its group then, and does not hold us.
async fn run(mut command: Command, capture: bool, patience: Duration) -> Option<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(if capture {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stderr(Stdio::null());
    let mut program = Group::spawn(command).ok()?;
    let mut stdout = program.take_stdout();
    let mut out = Vec::new();
    let work = async {
        let (status, too_much) = match stdout.as_mut() {
            Some(stdout) => {
                let read = read_bounded(stdout, &mut out, MAX_ANSWER);
                tokio::pin!(read);
                tokio::select! {
                    too_much = &mut read => {
                        // More than an answer: not one, and not waited for (it would
                        // wait on the full pipe until the patience ran out).
                        if too_much {
                            return false;
                        }
                        // The output ended: then its end.
                        (program.wait().await, false)
                    }
                    // Ended: what is still in the pipe is read.
                    status = program.wait() => {
                        let too_much = crate::rt::timeout(READ_GRACE, &mut read)
                            .await
                            .unwrap_or(false);
                        (status, too_much)
                    }
                }
            }
            None => (program.wait().await, false),
        };
        !too_much && status.is_ok_and(|status| status.success())
    };
    let succeeded = crate::rt::timeout(patience, work).await;
    // However it went, nothing of it stays.
    program.put_down().await;
    succeeded.unwrap_or(false).then_some(out)
}

async fn run_user_command(command: &str) {
    let mut shell = Command::new("sh");
    shell.arg("-c").arg(command);
    if run(shell, false, PATIENCE).await.is_none() {
        tracing::debug!("the notification click command failed or took too long");
    }
}

async fn raise_in_niri() {
    let mut list = Command::new("niri");
    list.args(["msg", "--json", "windows"]);
    let Some(out) = run(list, true, PATIENCE).await else {
        return;
    };
    let Some(id) = niri_window(&out, &ancestors(std::process::id())) else {
        tracing::debug!("no single niri window belongs to this terminal");
        return;
    };
    let mut focus = Command::new("niri");
    focus.args(["msg", "action", "focus-window", "--id", &id.to_string()]);
    let _ = run(focus, false, PATIENCE).await;
}

/// The window among niri's that belongs to one of these processes (ours first, then
/// its parents: the nearest one wins). A terminal that keeps several windows in one
/// process leaves no way to tell them apart by process; then the one that names us
/// in its title is taken, and failing that none: the wrong window in front would be
/// worse than none.
fn niri_window(json: &[u8], ancestors: &[u32]) -> Option<u64> {
    let windows: serde_json::Value = serde_json::from_slice(json).ok()?;
    let windows = windows.as_array()?;
    for pid in ancestors {
        let mine: Vec<&serde_json::Value> = windows
            .iter()
            .filter(|window| window["pid"].as_u64() == Some(u64::from(*pid)))
            .collect();
        match mine.as_slice() {
            [] => continue,
            [only] => return only["id"].as_u64(),
            several => {
                let mut named = several.iter().filter(|window| {
                    window["title"]
                        .as_str()
                        .is_some_and(|title| title.contains("matrix-rat"))
                });
                return match (named.next(), named.next()) {
                    (Some(one), None) => one["id"].as_u64(),
                    _ => None,
                };
            }
        }
    }
    None
}

/// This process and its parents, nearest first, as far as `/proc` tells.
fn ancestors(mut pid: u32) -> Vec<u32> {
    let mut chain = Vec::new();
    // A process tree is not deep; the bound is against a loop in bad data.
    while pid > 1 && chain.len() < 64 {
        chain.push(pid);
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            break;
        };
        match parent_of(&stat) {
            Some(parent) => pid = parent,
            None => break,
        }
    }
    chain
}

/// The parent's process id from a `/proc/<pid>/stat` line. The program's name comes
/// second, in brackets, and may itself hold spaces and brackets: the fields are
/// counted from its last closing bracket.
fn parent_of(stat: &str) -> Option<u32> {
    let after_name = &stat[stat.rfind(')')? + 1..];
    // After the name: the state, then the parent.
    after_name.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOWS: &str = r#"[
        {"id": 5, "pid": 100, "app_id": "kitty", "title": "matrix-rat", "is_focused": false},
        {"id": 7, "pid": 300, "app_id": "firefox", "title": "a page", "is_focused": true},
        {"id": 8, "pid": 400, "app_id": "kitty", "title": "shell", "is_focused": false},
        {"id": 9, "pid": 400, "app_id": "kitty", "title": "matrix-rat", "is_focused": false},
        {"id": 10, "pid": 500, "app_id": "foot", "title": "one", "is_focused": false},
        {"id": 11, "pid": 500, "app_id": "foot", "title": "two", "is_focused": false},
        {"id": 12, "pid": null, "app_id": null, "title": null, "is_focused": false}
    ]"#;

    #[test]
    fn the_window_of_the_terminal_we_run_in_is_found() {
        let find = |ancestors: &[u32]| niri_window(WINDOWS.as_bytes(), ancestors);
        // Ourselves, a shell, then the terminal.
        assert_eq!(find(&[900, 800, 100, 1]), Some(5));
        // Nothing of ours has a window (a multiplexer's server, say).
        assert_eq!(find(&[900, 800]), None);
        // The nearest parent with a window wins.
        assert_eq!(find(&[900, 100, 300]), Some(5));
        // One process, several windows: the one that names us.
        assert_eq!(find(&[900, 400]), Some(9));
        // No telling which: none.
        assert_eq!(find(&[900, 500]), None);
    }

    #[test]
    fn bad_answers_from_the_compositor_find_nothing() {
        assert_eq!(niri_window(b"", &[1]), None);
        assert_eq!(niri_window(b"{}", &[1]), None);
        assert_eq!(niri_window(b"[{\"pid\": 1}]", &[1]), None);
        assert_eq!(niri_window(b"[{\"id\": \"x\", \"pid\": 1}]", &[1]), None);
    }

    #[test]
    fn the_parent_is_read_past_a_name_with_spaces_and_brackets() {
        assert_eq!(parent_of("42 (bash) S 7 42 42 0"), Some(7));
        assert_eq!(parent_of("42 (a (odd) name) R 13 1 1"), Some(13));
        assert_eq!(parent_of("42 bash S 7"), None);
        assert_eq!(parent_of("42 (bash)"), None);
    }

    #[test]
    fn our_own_ancestors_start_with_us_and_end_before_init() {
        let chain = ancestors(std::process::id());
        assert_eq!(chain.first(), Some(&std::process::id()));
        assert!(chain.len() >= 2, "{chain:?}");
        assert!(!chain.contains(&1));
    }

    /// The number in the file at `path`, once it is there.
    async fn number(path: &std::path::Path) -> libc::pid_t {
        let wait = async {
            loop {
                if let Ok(text) = std::fs::read_to_string(path)
                    && let Ok(number) = text.trim().parse()
                {
                    return number;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .expect("the program started")
    }

    /// Waits for process `pid` to be gone (or a zombie that is not ours to reap).
    async fn gone(pid: libc::pid_t) -> bool {
        crate::audio::becomes(pid, |state| matches!(state, None | Some('Z' | 'X'))).await
    }

    fn sh(script: &str) -> Command {
        let mut shell = Command::new("sh");
        shell.args(["-c", script]);
        shell
    }

    const SHORT: Duration = Duration::from_millis(300);

    #[tokio::test]
    async fn a_program_that_never_ends_is_given_up_on() {
        let mut slow = Command::new("sleep");
        slow.arg("30");
        let started = crate::time::Instant::now();
        assert!(run(slow, true, SHORT).await.is_none());
        assert!(started.elapsed() < SHORT + Duration::from_secs(2));
        assert_eq!(
            run(sh("printf hello"), true, PATIENCE).await.as_deref(),
            Some(&b"hello"[..])
        );
        assert!(run(sh("exit 3"), true, PATIENCE).await.is_none());
        // Something left running with the output still open does not hold us when
        // the output is not wanted.
        let started = crate::time::Instant::now();
        assert_eq!(
            run(sh("sleep 30 & exit 0"), false, PATIENCE).await,
            Some(Vec::new())
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    /// A6-13: a helper given up on takes what it started with it. Before, only the
    /// helper was killed, and what it started ran on.
    #[tokio::test]
    async fn a_helper_given_up_on_leaves_nothing_running() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-focus-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("child");
        let script = format!("sleep 30 &\necho $! > '{}'\nwait", child.display());
        assert!(
            run(sh(&script), false, Duration::from_secs(1))
                .await
                .is_none()
        );
        let left = number(&child).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gone(left).await, "what it started is gone");
    }

    /// Review L1: a helper that writes more than an answer is given up on as soon as
    /// it has, and nothing of it stays. Before, it was waited for: on its full pipe,
    /// until the patience ran out.
    #[tokio::test]
    async fn a_helper_that_writes_too_much_is_given_up_on_at_once() {
        let dir =
            std::env::temp_dir().join(format!("matrix-rat-focus-much-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid = dir.join("pid");
        let script = format!("echo $$ > '{}'\nexec yes", pid.display());
        let started = crate::time::Instant::now();
        assert!(
            run(sh(&script), true, Duration::from_secs(20))
                .await
                .is_none()
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        let left = number(&pid).await;
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gone(left).await, "it is gone");
    }

    /// A6-13: a helper whose answer is wanted ends, but something it started holds
    /// its output. Its answer counts at once. Before, the thread reading it waited for
    /// the end of the output: as long as the thing left behind lived.
    #[tokio::test]
    async fn an_answer_comes_when_the_helper_ends_not_its_output() {
        let started = crate::time::Instant::now();
        assert_eq!(
            run(
                sh("echo windows; sleep 30 &"),
                true,
                Duration::from_secs(20)
            )
            .await
            .as_deref(),
            Some(&b"windows\n"[..])
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// A6-13: clicks while a window is being raised start no helpers of their own
    /// (before, each click started a thread and a helper, without bound).
    #[tokio::test]
    async fn one_window_raise_runs_at_a_time() {
        let dir = std::env::temp_dir().join(format!("matrix-rat-raise-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mark = dir.join("ran");
        let command = format!("echo ran >> '{}'; sleep 0.5", mark.display());
        for _ in 0..5 {
            raise_window(&command);
        }
        // The first one's task runs; the others started nothing.
        let started = crate::time::Instant::now();
        while RAISING.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::fs::read_to_string(&mark).unwrap(), "ran\n");
        // Done: the next click raises again.
        raise_window(&command);
        while RAISING.load(Ordering::Acquire) && started.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::fs::read_to_string(&mark).unwrap(), "ran\nran\n");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
