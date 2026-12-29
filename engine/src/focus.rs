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
//! run as the app's other programs do ([`child::run`]).

use std::future::pending;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::child::{self, PROGRAMS, Program};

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

/// Runs a helper to its end or until `patience` runs out, and returns what it wrote (if
/// `wanted`; else nothing) if it succeeded. More than [`MAX_ANSWER`] is no answer.
async fn run(command: Command, wanted: bool, patience: Duration) -> Option<Vec<u8>> {
    let program = Program {
        command,
        input: None,
        output: wanted.then_some(MAX_ANSWER),
    };
    child::run(program, PROGRAMS.limit(patience), pending())
        .await
        .answer()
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

    fn sh(script: &str) -> Command {
        let mut shell = Command::new("sh");
        shell.args(["-c", script]);
        shell
    }

    #[tokio::test]
    async fn an_answer_counts_only_from_a_helper_that_succeeds_in_time() {
        let long = Duration::from_secs(60);
        assert_eq!(
            run(sh("printf hello"), true, long).await.as_deref(),
            Some(&b"hello"[..])
        );
        // Nobody wants its answer.
        assert_eq!(run(sh("printf hello"), false, long).await, Some(Vec::new()));
        assert_eq!(run(sh("printf hello; exit 3"), true, long).await, None);
        assert_eq!(run(sh("exec yes"), true, long).await, None);
        let short = Duration::from_millis(300);
        assert_eq!(run(sh("exec sleep 600"), true, short).await, None);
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
