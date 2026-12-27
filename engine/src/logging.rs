//! File logging. A TUI must never write logs to stdout or stderr; the push gateway, a
//! service without a screen, logs to stderr.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

use crate::paths::Paths;

/// How many daily log files are kept, today's among them: a program that runs for
/// weeks (`serve`) does not fill the disk with them. Older ones are deleted when
/// logging starts and when a new day begins.
const KEEP_LOGS: usize = 14;

/// The start of every log file's name; a day's file has its date after it
/// (`matrix-rat.log.2026-12-17`, the day in UTC).
const LOG_NAME: &str = "matrix-rat.log";

/// What is logged unless `MATRIX_RAT_LOG` says otherwise: this program's own notes, and
/// nothing from the libraries. Most of the SDK's warnings and errors carry room, user,
/// device or event ids, or an error as it came, and the spans around them add more ids to
/// every line; so do new crates of the SDK, and a filter by target cannot name them in
/// advance. This program logs every failure it handles itself, by kind and without those.
const DEFAULT_FILTER: &str = "off,matrix_rat=info";

/// Starts logging to `<log_dir>/matrix-rat.log` (rotated daily, the last [`KEEP_LOGS`]
/// days kept).
/// Level comes from `MATRIX_RAT_LOG` (e.g. `matrix_rat=debug`, `matrix_rat=info,matrix_sdk=warn`);
/// default [`DEFAULT_FILTER`]. What a library writes then goes in as it came, ids and all.
/// Keep the returned guard alive: dropping it flushes and stops the writer.
pub fn init(paths: &Paths) -> Result<WorkerGuard> {
    let (writer, guard) = tracing_appender::non_blocking(appender(&paths.log_dir)?);
    let filter = EnvFilter::try_from_env("MATRIX_RAT_LOG")
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    tracing_subscriber::fmt()
        .with_writer(writer)
        .with_ansi(false)
        .with_env_filter(filter)
        .try_init()
        .map_err(|err| anyhow::anyhow!("could not start logging: {err}"))?;
    Ok(guard)
}

/// The daily log files in `dir`, of which the last [`KEEP_LOGS`] are kept. (Their
/// names are those `tracing_appender::rolling::daily` gave them before.)
fn appender(dir: &Path) -> Result<DailyLogs> {
    // Not with the appender's own `max_log_files`: it counts before today's file is
    // opened (a second start on one day keeps a day less), goes by when a file was
    // made rather than the day in its name, and says on standard error, path and all,
    // what it could not delete.
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix(LOG_NAME)
        .build(dir)
        .context("could not open the log file")?;
    // Today's file is open: it is among those kept.
    prune(dir, KEEP_LOGS);
    Ok(DailyLogs {
        appender,
        dir: dir.to_owned(),
        day: utc_day(),
    })
}

/// The daily log files, pruned again on the first line of each new day (the line
/// that opens its file).
struct DailyLogs {
    appender: RollingFileAppender,
    dir: PathBuf,
    /// The day (in UTC, counted from 1970) they were last pruned on.
    day: u64,
}

impl io::Write for DailyLogs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.appender.write(buf)?;
        let today = utc_day();
        if today != self.day {
            self.day = today;
            prune(&self.dir, KEEP_LOGS);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.appender.flush()
    }
}

/// Today, in days since 1970 in UTC: when the appender begins a new file.
fn utc_day() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / 86_400)
}

/// Deletes the oldest daily log files in `dir` beyond the newest `keep`, by the date
/// in their names. Nothing else in the folder is touched. What cannot be deleted is
/// left without a word (it is tried again the next day): logging writes nothing on the
/// screen and names no path.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut days: Vec<(String, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let date = name.strip_prefix(LOG_NAME)?.strip_prefix('.')?;
            if !is_date(date) || !entry.file_type().ok()?.is_file() {
                return None;
            }
            Some((date.to_owned(), entry.path()))
        })
        .collect();
    if days.len() <= keep {
        return;
    }
    // `YYYY-MM-DD` sorts as the days do.
    days.sort();
    let excess = days.len() - keep;
    for (_, path) in days.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether `text` is a date as the daily files are named by: `YYYY-MM-DD`.
fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, byte)| match at {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Starts logging to standard error, for `matrix-rat push-gateway`: a service whose
/// standard error goes to the system's journal, which adds the time. The same filter
/// as [`init`].
pub fn init_stderr() -> Result<()> {
    let filter = EnvFilter::try_from_env("MATRIX_RAT_LOG")
        .unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .with_env_filter(filter)
        .try_init()
        .map_err(|err| anyhow::anyhow!("could not start logging: {err}"))
}

/// What this thread logs while it lives, for the tests of what a line holds (without its
/// time).
#[cfg(test)]
pub(crate) struct ThreadLog {
    written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    _logging: tracing::subscriber::DefaultGuard,
    _second: tracing::Dispatch,
}

#[cfg(test)]
impl ThreadLog {
    /// With `filter` as `MATRIX_RAT_LOG` would have it.
    pub(crate) fn start(filter: &str) -> Self {
        #[derive(Clone, Default)]
        struct Written(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

        impl io::Write for Written {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().expect("not poisoned").extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        // tracing remembers for each call site whether anyone listens. While one subscriber
        // is registered, it asks the thread that reaches a call site first: another test's
        // thread, without a subscriber, would make a call site the tests share silent for
        // good. With a second one registered (it takes nothing) it asks every registered
        // subscriber, this one among them; and what was remembered before is asked anew.
        let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
        let written = Written::default();
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .without_time()
            .with_env_filter(EnvFilter::try_new(filter).expect("the filter parses"))
            .finish();
        let logging = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();
        Self {
            written: written.0,
            _logging: logging,
            _second: second,
        }
    }

    pub(crate) fn text(&self) -> String {
        let log = self.written.lock().expect("not poisoned").clone();
        String::from_utf8(log).expect("the log is text")
    }
}

/// What `run` logs on this thread (see [`ThreadLog`]).
#[cfg(test)]
pub(crate) fn logged(filter: &str, run: impl FnOnce()) -> String {
    let log = ThreadLog::start(filter);
    run();
    log.text()
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::{DEFAULT_FILTER, KEEP_LOGS, appender, logged};
    use crate::notify::tests::TempDir;

    /// The names of the daily log files in `dir`, in order.
    fn daily_logs(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("matrix-rat.log."))
            .collect();
        names.sort();
        names
    }

    fn today() -> String {
        format!(
            "matrix-rat.log.{}",
            jiff::Timestamp::now().strftime("%Y-%m-%d")
        )
    }

    /// Of the daily log files, the last [`KEEP_LOGS`] days are kept, today's among
    /// them, chosen by the date in their names (here the newest were made first), and
    /// nothing else in the folder is touched.
    #[test]
    fn only_the_last_two_weeks_of_logs_are_kept() {
        let dir = TempDir::new("log-retention");
        // Twenty days of logs, newest first, and what is not a day's log.
        for day in (1..=20).rev() {
            let name = format!("matrix-rat.log.2020-01-{day:02}");
            std::fs::write(dir.0.join(name), "a day's log\n").unwrap();
        }
        for other in ["last-crash.txt", "matrix-rat.log", "matrix-rat.log.notes"] {
            std::fs::write(dir.0.join(other), "kept\n").unwrap();
        }
        std::fs::create_dir(dir.0.join("matrix-rat.log.2019-01-01")).unwrap();
        let mut log = appender(&dir.0).unwrap();
        log.write_all(b"today\n").unwrap();
        log.flush().unwrap();
        let mut kept: Vec<String> = (8..=20)
            .map(|day| format!("matrix-rat.log.2020-01-{day:02}"))
            .collect();
        kept.push(today());
        kept.push("matrix-rat.log.2019-01-01".to_owned());
        kept.push("matrix-rat.log.notes".to_owned());
        kept.sort();
        assert_eq!(daily_logs(&dir.0), kept);
        assert_eq!(KEEP_LOGS, 14);
        assert!(dir.0.join("last-crash.txt").exists());
        assert!(dir.0.join("matrix-rat.log").exists());
    }

    /// A second start on the same day keeps the same two weeks: today's file counts
    /// once.
    #[test]
    fn a_second_start_on_one_day_keeps_two_weeks() {
        let dir = TempDir::new("log-same-day");
        for day in 1..=13 {
            let name = format!("matrix-rat.log.2020-01-{day:02}");
            std::fs::write(dir.0.join(name), "a day's log\n").unwrap();
        }
        for _ in 0..2 {
            let mut log = appender(&dir.0).unwrap();
            log.write_all(b"started\n").unwrap();
            log.flush().unwrap();
            assert_eq!(daily_logs(&dir.0).len(), KEEP_LOGS);
        }
        assert!(daily_logs(&dir.0).contains(&today()));
    }

    /// A file that cannot be deleted is left as it is, without a panic (and without a
    /// word: nothing here writes to the screen).
    #[test]
    fn a_log_that_cannot_be_deleted_is_left_quietly() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = TempDir::new("log-locked");
        for day in 1..=20 {
            let name = format!("matrix-rat.log.2020-01-{day:02}");
            std::fs::write(dir.0.join(name), "a day's log\n").unwrap();
        }
        let locked = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(&dir.0, locked).unwrap();
        super::prune(&dir.0, KEEP_LOGS);
        let left = daily_logs(&dir.0).len();
        std::fs::set_permissions(&dir.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(left, 20);
        super::prune(&dir.0, KEEP_LOGS);
        assert_eq!(daily_logs(&dir.0).len(), KEEP_LOGS);
    }

    #[test]
    fn only_a_date_is_a_days_name() {
        assert!(super::is_date("2026-12-17"));
        for not in [
            "2026-12-1",
            "2026-12-17x",
            "2026_12_17",
            "notes",
            "",
            "２０２６-12-17",
        ] {
            assert!(!super::is_date(not), "{not}");
        }
    }

    /// The default filter parses, keeps out every line of the libraries, whatever its
    /// level and crate (also ones the SDK adds later), and lets this program's notes in.
    #[test]
    fn the_default_filter_keeps_out_the_libraries() {
        let log = logged(DEFAULT_FILTER, || {
            tracing::warn!(target: "matrix_sdk_search::index::builder", "index made anew");
            tracing::error!(target: "matrix_sdk_search::index::builder", "index error");
            tracing::warn!(target: "matrix_sdk::http_client", "server answer");
            tracing::warn!(target: "matrix_sdk::notification_settings", "push rule");
            tracing::warn!(target: "matrix_sdk_crypto::identities::manager", "own device");
            tracing::error!(target: "matrix_sdk_ui::sync_service", "sync error");
            tracing::error!(target: "matrix_sdk_future_crate", "new crate");
            tracing::warn!(target: "hyper_util::client", "connection");
            tracing::info!(target: "matrix_sdk::latest_events", "sdk note");
            tracing::info!(target: "matrix_rat::logging", "own note");
            tracing::warn!(target: "matrix_rat::matrix", "own warning");
            // `main.rs` logs under the crate's bare name; the panic hook at error.
            tracing::info!(target: "matrix_rat", "start note");
            tracing::error!(target: "matrix_rat::shell::terminal", "own panic");
            tracing::debug!(target: "matrix_rat::matrix", "own detail");
        });
        for gone in [
            "index made anew",
            "index error",
            "server answer",
            "push rule",
            "own device",
            "sync error",
            "new crate",
            "connection",
            "sdk note",
            "own detail",
        ] {
            assert!(!log.contains(gone), "{gone} was logged");
        }
        for kept in ["own note", "own warning", "start note", "own panic"] {
            assert!(log.contains(kept), "{kept} was not logged");
        }
    }

    /// `EnvFilter` matches targets by prefix, so `off,matrix_rat=info` and
    /// `docs/PUSH-GATEWAY.md`'s `MATRIX_RAT_LOG=matrix_rat=debug` keep covering `matrix_rat_engine`
    /// once the core moves into its own crate, while still keeping out the libraries.
    #[test]
    fn engine_target_matches_the_matrix_rat_filter() {
        let default_log = logged(DEFAULT_FILTER, || {
            tracing::info!(target: "matrix_rat_engine::matrix", "engine info");
            tracing::warn!(target: "matrix_rat_engine::watch", "engine warn");
            tracing::info!(target: "matrix_rat_engine", "engine bare");
            tracing::debug!(target: "matrix_rat_engine::matrix", "engine debug");
            tracing::warn!(target: "matrix_sdk::http_client", "sdk warn");
            tracing::error!(target: "matrix_sdk_ui::sync_service", "sdk ui error");
        });
        for kept in ["engine info", "engine warn", "engine bare"] {
            assert!(default_log.contains(kept), "{kept} was not logged");
        }
        for gone in ["engine debug", "sdk warn", "sdk ui error"] {
            assert!(!default_log.contains(gone), "{gone} was logged");
        }

        let debug_log = logged("matrix_rat=debug", || {
            tracing::debug!(target: "matrix_rat_engine::matrix", "engine debug");
            tracing::info!(target: "matrix_rat_engine::logging", "engine info");
            tracing::debug!(target: "matrix_rat", "binary debug");
            tracing::trace!(target: "matrix_rat_engine::matrix", "engine trace");
            tracing::warn!(target: "matrix_sdk::http_client", "sdk warn");
        });
        for kept in ["engine debug", "engine info", "binary debug"] {
            assert!(debug_log.contains(kept), "{kept} was not logged");
        }
        for gone in ["engine trace", "sdk warn"] {
            assert!(!debug_log.contains(gone), "{gone} was logged");
        }
    }
}
