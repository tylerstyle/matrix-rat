//! File logging. A TUI must never write logs to stdout or stderr; the push gateway, a
//! service without a screen, logs to stderr.

use std::path::Path;

use anyhow::{Context as _, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

use crate::paths::Paths;

/// How many daily log files are kept, today's among them: a program that runs for
/// weeks (`serve`) does not fill the disk with them. Older ones are deleted when
/// logging starts and when a new day begins.
const KEEP_LOGS: usize = 14;

/// What is logged unless `MATRIX_RAT_LOG` says otherwise: this program's own notes, and
/// nothing from the libraries. Most of the SDK's warnings and errors carry room, user,
/// device or event ids, or an error as it came (in matrix-sdk 0.20 about three in four),
/// and the spans around them add more ids to every line; so do new crates of the SDK, and
/// a filter by target cannot name them in advance. This program logs every failure it
/// handles itself, by kind and without those.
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
fn appender(dir: &Path) -> Result<RollingFileAppender> {
    RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("matrix-rat.log")
        .max_log_files(KEEP_LOGS)
        .build(dir)
        .context("could not open the log file")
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

#[cfg(test)]
mod tests {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::EnvFilter;

    use super::{DEFAULT_FILTER, KEEP_LOGS, appender};
    use crate::notify::tests::TempDir;

    /// Of the daily log files, the last [`KEEP_LOGS`] are kept, today's among them, and
    /// nothing else in the folder is touched.
    #[test]
    fn only_the_last_two_weeks_of_logs_are_kept() {
        let dir = TempDir::new("log-retention");
        // Twenty days of logs, oldest first, and the crash note.
        for day in 1..=20 {
            let name = format!("matrix-rat.log.2020-01-{day:02}");
            std::fs::write(dir.0.join(name), "a day's log\n").unwrap();
        }
        std::fs::write(dir.0.join("last-crash.txt"), "a crash\n").unwrap();
        let mut log = appender(&dir.0).unwrap();
        log.write_all(b"today\n").unwrap();
        log.flush().unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        let logs = names
            .iter()
            .filter(|name| name.starts_with("matrix-rat.log."))
            .count();
        assert_eq!(logs, KEEP_LOGS, "{names:?}");
        assert!(names.iter().any(|name| name == "last-crash.txt"));
        // Today's is among them (a date after 2020).
        assert!(
            names
                .iter()
                .any(|name| name.as_str() > "matrix-rat.log.2021"),
            "{names:?}"
        );
    }

    /// What was written to the log, kept in memory.
    #[derive(Clone, Default)]
    struct Written(Arc<Mutex<Vec<u8>>>);

    impl Write for Written {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("not poisoned").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The default filter parses, keeps out every line of the libraries, whatever its
    /// level and crate (also ones the SDK adds later), and lets this program's notes in.
    #[test]
    fn the_default_filter_keeps_out_the_libraries() {
        let written = Written::default();
        let writer = written.clone();
        let filter = EnvFilter::try_new(DEFAULT_FILTER).expect("the default filter parses");
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .with_env_filter(filter)
            .finish();
        tracing::subscriber::with_default(subscriber, || {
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
        let log = String::from_utf8(written.0.lock().expect("not poisoned").clone())
            .expect("the log is text");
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
        let capture = |spec: &str, emit: fn()| {
            let written = Written::default();
            let writer = written.clone();
            let filter = EnvFilter::try_new(spec).expect("filter parses");
            let subscriber = tracing_subscriber::fmt()
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .with_env_filter(filter)
                .finish();
            tracing::subscriber::with_default(subscriber, emit);
            String::from_utf8(written.0.lock().expect("not poisoned").clone())
                .expect("the log is text")
        };

        let default_log = capture(DEFAULT_FILTER, || {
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

        let debug_log = capture("matrix_rat=debug", || {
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
