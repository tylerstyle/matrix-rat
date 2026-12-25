//! Live theme reload: watches the config and themes directories, and listens for
//! SIGUSR1 (sent by `matrix-rat --reload-theme`, for theme generators' hooks).

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use notify::{EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::paths::Paths;

/// Tools write a theme in several steps (temp file, rename); wait for them to finish.
const SETTLE: Duration = Duration::from_millis(120);

/// Yields `()` whenever the theme should be loaded again. Keep the watcher alive.
pub struct ThemeWatch {
    _watcher: Option<RecommendedWatcher>,
    changes: UnboundedReceiver<()>,
    /// When the current burst of changes is considered over. Kept here, not in the
    /// future, so that a change is never lost when `changed()` is cancelled.
    settle_at: Option<tokio::time::Instant>,
}

impl ThemeWatch {
    pub fn start(paths: &Paths) -> Result<Self> {
        let (sender, changes) = unbounded_channel();

        // Directories are watched rather than files: generators and editors replace
        // files by renaming, which a watch on the old file would never see.
        std::fs::create_dir_all(paths.themes_dir()).ok();
        let file_sender = sender.clone();
        let mut told = false;
        let handler = move |event: notify::Result<notify::Event>| match event {
            Ok(event) => {
                if reloads(&event) {
                    let _ = file_sender.send(());
                }
            }
            // Not a reason to reload: an error that comes again and again would reload
            // the theme as often. Said once; the watch goes on.
            Err(err) => {
                if !told {
                    told = true;
                    tracing::warn!(why = %crate::logsafe::kind(&err), "the theme watch failed; a change may be missed");
                }
            }
        };
        // Creations, removals and changes only: reading a theme, as every reload does,
        // would otherwise wake the watch for nothing.
        let config = notify::Config::default().with_event_kinds(EventKindMask::CORE);
        let mut watcher = match RecommendedWatcher::new(handler, config) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                tracing::warn!(why = %crate::logsafe::kind(&err), "themes will not reload by themselves");
                None
            }
        };
        if let Some(watcher) = watcher.as_mut() {
            for dir in [paths.config_dir.as_path(), paths.themes_dir().as_path()] {
                if let Err(err) = watch(watcher, dir) {
                    tracing::warn!(why = %crate::logsafe::kind_any(&err), "themes will not reload by themselves");
                }
            }
        }

        let mut usr1 =
            signal(SignalKind::user_defined1()).context("could not listen for SIGUSR1")?;
        tokio::spawn(async move {
            while usr1.recv().await.is_some() {
                if sender.send(()).is_err() {
                    return;
                }
            }
        });

        Ok(Self {
            _watcher: watcher,
            changes,
            settle_at: None,
        })
    }

    /// Waits for a change, then briefly for the burst of changes around it to end.
    ///
    /// Safe to cancel and call again (it is one branch of the event loop's `select!`):
    /// a change that was already received is remembered in `settle_at`.
    pub async fn changed(&mut self) {
        let settle_at = match self.settle_at {
            Some(at) => at,
            None => {
                if self.changes.recv().await.is_none() {
                    // Nothing can ever arrive; never resolve.
                    std::future::pending::<()>().await;
                }
                let at = tokio::time::Instant::now() + SETTLE;
                self.settle_at = Some(at);
                at
            }
        };
        tokio::time::sleep_until(settle_at).await;
        self.settle_at = None;
        // Whatever arrived meanwhile is covered by the reload that follows.
        while self.changes.try_recv().is_ok() {}
    }
}

/// Whether an event may have changed a theme or the config: a `.toml` file was
/// written, made, removed or renamed, or events were lost (the system's queue ran
/// over), after which any of them may have been.
fn reloads(event: &notify::Event) -> bool {
    event.need_rescan()
        || (!event.kind.is_access()
            && event
                .paths
                .iter()
                .any(|path| path.extension().is_some_and(|ext| ext == "toml")))
}

fn watch(watcher: &mut RecommendedWatcher, dir: &Path) -> Result<()> {
    watcher
        .watch(dir, RecursiveMode::NonRecursive)
        .with_context(|| format!("could not watch {}", dir.display()))
}

/// Has the reload signal ignored from here on, until something listens for it (as
/// [`ThemeWatch::start`] does). To be called before the profile's lock is taken:
/// from that moment `matrix-rat --reload-theme` takes this process for a running
/// instance and signals it, and a signal that nothing handles ends the program. The
/// app listens only once its screen is set up, and `matrix-rat serve` never does (it
/// has no theme).
pub fn ignore_reload_signal() {
    // SAFETY: sets how one signal is handled, with the constant for "ignore"; no
    // handler of ours is involved.
    unsafe {
        libc::signal(libc::SIGUSR1, libc::SIG_IGN);
    }
}

/// `matrix-rat --reload-theme`: asks every running instance to reload its theme.
/// Returns how many were told.
///
/// A pid file alone proves nothing: after a crash the number may belong to another
/// program, and SIGUSR1 would end it. A running instance keeps its pid file locked, so
/// only files that are locked right now are trusted, and the process is checked to be
/// this program before it is signalled.
pub fn signal_running_instances(paths: &Paths) -> usize {
    let Ok(entries) = std::fs::read_dir(&paths.runtime_dir) else {
        return 0;
    };
    let mut told = 0;
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.extension().is_none_or(|ext| ext != "pid") {
            continue;
        }
        let Ok(file) = std::fs::OpenOptions::new().write(true).open(&path) else {
            continue;
        };
        match file.try_lock() {
            // Nobody holds it: left behind by an instance that is gone.
            Ok(()) => {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(_)) => continue,
        }
        // Only ever a plain process number, never anything else from the file.
        let pid = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.trim().parse::<u32>().ok())
            .filter(|pid| *pid > 1);
        let Some(pid) = pid else { continue };
        if !is_this_program(pid) {
            continue;
        }
        if send_reload(pid) {
            told += 1;
        }
    }
    told
}

/// Sends the reload signal to process `pid` (above 1: never "all of them" or init), by
/// the system call itself. Not by the `kill` program: a minimal `PATH` (a service's, a
/// Nix wrapper's) may not have it, and then nothing was reloaded, without a word.
fn send_reload(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if pid <= 1 {
        return false;
    }
    // SAFETY: a plain system call, to one process above init.
    unsafe { libc::kill(pid, libc::SIGUSR1) == 0 }
}

/// The binary's name, which Linux puts in `/proc/<pid>/comm` (truncated at 15 bytes;
/// `"matrix-rat"` is 10). Kept as a literal rather than `env!("CARGO_PKG_NAME")`, which
/// reads `"matrix-rat-engine"` once this module lives in the engine crate.
const BINARY_NAME: &str = "matrix-rat";

fn comm_matches(comm: &str) -> bool {
    comm.trim() == BINARY_NAME
}

/// Whether process `pid` is a matrix-rat. Where the system cannot tell us (no /proc),
/// the lock on the pid file has to be proof enough.
fn is_this_program(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/comm")) {
        Ok(name) => comm_matches(&name),
        Err(_) => !std::path::Path::new("/proc/self").exists(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What becomes of a child process that sends itself the reload signal: its exit
    /// code, or the signal that ended it.
    fn child_after_the_reload_signal(ignored: bool) -> (Option<i32>, Option<i32>) {
        // SAFETY: the child calls only what may be called after `fork` in a program
        // with threads (`signal`, `raise`, `_exit`), and the parent waits for it.
        unsafe {
            let child = libc::fork();
            assert!(child >= 0, "fork");
            if child == 0 {
                if ignored {
                    ignore_reload_signal();
                } else {
                    libc::signal(libc::SIGUSR1, libc::SIG_DFL);
                }
                libc::raise(libc::SIGUSR1);
                libc::_exit(0);
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            (
                libc::WIFEXITED(status).then(|| libc::WEXITSTATUS(status)),
                libc::WIFSIGNALED(status).then(|| libc::WTERMSIG(status)),
            )
        }
    }

    /// Why the signal is ignored before the profile's lock is taken: unhandled, it
    /// ends the program that `--reload-theme` found by that lock.
    #[test]
    fn the_reload_signal_ends_a_program_unless_it_is_ignored() {
        assert_eq!(
            child_after_the_reload_signal(false),
            (None, Some(libc::SIGUSR1))
        );
        assert_eq!(child_after_the_reload_signal(true), (Some(0), None));
    }

    #[tokio::test]
    async fn file_changes_renames_and_recreations_are_noticed() {
        let root = std::env::temp_dir().join(format!("matrix-rat-watch-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "t".into(),
        };
        paths.create_dirs().unwrap();
        let mut watch = ThemeWatch::start(&paths).unwrap();
        let theme = paths.themes_dir().join("x.toml");

        // A plain write.
        std::fs::write(&theme, "[palette]\n").unwrap();
        tokio::time::timeout(Duration::from_secs(5), watch.changed())
            .await
            .expect("write was not noticed");

        // Replace by rename, as generators and editors do; twice, to prove the watch
        // survives the first replacement.
        for n in 0..2 {
            let temp = paths.themes_dir().join("x.toml.tmp");
            std::fs::write(&temp, format!("# {n}\n[palette]\n")).unwrap();
            std::fs::rename(&temp, &theme).unwrap();
            tokio::time::timeout(Duration::from_secs(5), watch.changed())
                .await
                .expect("rename was not noticed");
        }

        // A change in place of the file that is there now.
        std::fs::write(&theme, "# edited\n[palette]\n").unwrap();
        tokio::time::timeout(Duration::from_secs(5), watch.changed())
            .await
            .expect("an edit in place was not noticed");

        // Removed, then made again.
        std::fs::remove_file(&theme).unwrap();
        tokio::time::timeout(Duration::from_secs(5), watch.changed())
            .await
            .expect("removal was not noticed");
        std::fs::write(&theme, "# again\n[palette]\n").unwrap();
        tokio::time::timeout(Duration::from_secs(5), watch.changed())
            .await
            .expect("the new file was not noticed");

        // The config, in the folder above, is watched too.
        std::fs::write(paths.config_file(), "theme = \"x\"\n").unwrap();
        tokio::time::timeout(Duration::from_secs(5), watch.changed())
            .await
            .expect("a change of the config was not noticed");

        // Unrelated files do not trigger a reload, nor does reading a theme, as every
        // reload does.
        std::fs::write(paths.themes_dir().join("notes.txt"), "x").unwrap();
        std::fs::read_to_string(&theme).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(600), watch.changed())
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn changes_to_toml_files_and_lost_events_reload_and_nothing_else_does() {
        use notify::event::{
            AccessKind, AccessMode, CreateKind, DataChange, Flag, ModifyKind, RemoveKind,
            RenameMode,
        };
        use notify::{Event, EventKind};

        let on = |kind: EventKind, file: &str| {
            Event::new(kind).add_path(std::path::PathBuf::from("/config/themes").join(file))
        };
        for kind in [
            EventKind::Create(CreateKind::File),
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
            EventKind::Modify(ModifyKind::Name(RenameMode::From)),
            EventKind::Remove(RemoveKind::File),
        ] {
            assert!(reloads(&on(kind, "x.toml")), "{kind:?}");
            assert!(!reloads(&on(kind, "x.toml.tmp")), "{kind:?}");
        }
        let read = EventKind::Access(AccessKind::Close(AccessMode::Read));
        assert!(!reloads(&on(read, "x.toml")));
        assert!(!reloads(&Event::new(EventKind::Any)));
        // The system's queue ran over: the event names no file, and anything may
        // have changed.
        assert!(reloads(
            &Event::new(EventKind::Other).set_flag(Flag::Rescan)
        ));
    }

    #[tokio::test]
    async fn a_change_survives_cancellation() {
        let (sender, changes) = unbounded_channel();
        let mut watch = ThemeWatch {
            _watcher: None,
            changes,
            settle_at: None,
        };
        sender.send(()).unwrap();
        // Cancelled during the settle time, as happens when another event arrives in
        // the event loop...
        assert!(
            tokio::time::timeout(Duration::from_millis(20), watch.changed())
                .await
                .is_err()
        );
        // ...the change is still reported by the next call.
        tokio::time::timeout(Duration::from_secs(2), watch.changed())
            .await
            .expect("the change was lost");
        // And only once.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), watch.changed())
                .await
                .is_err()
        );
    }

    #[test]
    fn only_locked_pid_files_of_this_program_are_signalled() {
        let root = std::env::temp_dir().join(format!("matrix-rat-pids-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "t".into(),
        };
        paths.create_dirs().unwrap();
        // Leftovers: a live but unrelated process (this test), nonsense, a dead pid.
        std::fs::write(
            paths.runtime_dir.join("a.pid"),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        std::fs::write(paths.runtime_dir.join("b.pid"), "-1; rm -rf /\n").unwrap();
        std::fs::write(paths.runtime_dir.join("c.pid"), "4194000\n").unwrap();
        std::fs::write(paths.runtime_dir.join("d.txt"), "123\n").unwrap();
        // Nothing is signalled (we are still alive to assert it), leftovers are removed.
        assert_eq!(signal_running_instances(&paths), 0);
        for name in ["a.pid", "b.pid", "c.pid"] {
            assert!(!paths.runtime_dir.join(name).exists(), "{name}");
        }
        assert!(paths.runtime_dir.join("d.txt").exists());

        // A held lock marks a live instance: its file is never removed. It is not
        // signalled here either, because this test binary is not matrix-rat.
        let lock = crate::lock::ProfileLock::acquire(&paths).unwrap();
        assert_eq!(signal_running_instances(&paths), 0);
        assert!(paths.pid_file().exists());
        drop(lock);
        let _ = std::fs::remove_dir_all(root);
    }

    /// `--reload-theme` reaches a running instance whatever its `PATH`: it ran the
    /// `kill` program, which a bare one (a service's, a Nix wrapper's) may not have, and
    /// then nothing was reloaded, without a word. The instance here is a shell under
    /// this program's name that ends with 7 on the signal; `--reload-theme` runs in a
    /// copy of this test program whose `PATH` holds nothing at all
    /// (`reload_theme_in_a_bare_environment`).
    #[test]
    fn the_reload_signal_needs_no_program_on_path() {
        use std::io::Write;
        let root = std::env::temp_dir().join(format!("matrix-rat-reload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (run, empty) = (root.join("run"), root.join("empty"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(&empty).unwrap();
        // A shell under this program's name, as `/proc/<pid>/comm` tells it.
        let named = root.join(BINARY_NAME);
        std::os::unix::fs::symlink("/bin/sh", &named).unwrap();
        let ready = root.join("ready");
        let mut instance = std::process::Command::new(&named)
            .args([
                "-c",
                // For as long as this test program is there, should it be killed meanwhile.
                "trap 'exit 7' USR1; : > \"$1\"; \
                 while kill -0 $PPID 2> /dev/null; do sleep 0.05; done",
                "sh",
            ])
            .arg(&ready)
            .spawn()
            .unwrap();
        let started = crate::time::Instant::now();
        while !ready.exists() && started.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Its pid file, locked as a running instance keeps it.
        let mut pid = std::fs::File::create(run.join("t.pid")).unwrap();
        pid.try_lock().unwrap();
        writeln!(pid, "{}", instance.id()).unwrap();

        let reloaded = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "watch::tests::reload_theme_in_a_bare_environment",
                "--ignored",
                "--test-threads=1",
                "--quiet",
            ])
            .env_clear()
            .env("PATH", &empty)
            .env("MATRIX_RAT_TEST_RELOAD_ROOT", &root)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        let ended = loop {
            match instance.try_wait().unwrap() {
                Some(status) => break status.code(),
                None if started.elapsed() < Duration::from_secs(20) => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                None => {
                    let _ = instance.kill();
                    let _ = instance.wait();
                    break None;
                }
            }
        };
        drop(pid);
        let _ = std::fs::remove_dir_all(&root);
        assert!(reloaded.success(), "the instance was told");
        assert_eq!(ended, Some(7), "the instance had the signal");
    }

    /// The other half of `the_reload_signal_needs_no_program_on_path`; does nothing when
    /// run on its own.
    #[test]
    #[ignore = "run by the_reload_signal_needs_no_program_on_path, in a bare environment"]
    fn reload_theme_in_a_bare_environment() {
        let Some(root) = std::env::var_os("MATRIX_RAT_TEST_RELOAD_ROOT") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "t".into(),
        };
        assert_eq!(signal_running_instances(&paths), 1);
    }

    #[test]
    fn comm_matches_the_binary_name_only() {
        // Linux truncates `/proc/<pid>/comm` at 15 bytes (`TASK_COMM_LEN - 1`).
        assert!(BINARY_NAME.len() <= 15);
        assert!(comm_matches("matrix-rat\n"));
        assert!(comm_matches("matrix-rat"));
        assert!(!comm_matches("matrix-rat-engine\n"));
        assert!(!comm_matches("matrix-rat-engi\n"));
        assert!(!comm_matches("matrix-rat2\n"));
        assert!(!comm_matches(""));
    }
}
