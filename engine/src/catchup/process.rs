//! The summary command on this machine: found on `PATH` without running it, then
//! started without a shell in a process group of its own, given the text, listened
//! to and killed with all it started.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{Command, Done, Failure, NoCommand, OUTPUT_MAX, Outcome, Request, TIME_LIMIT, clean};
use crate::audio::{Group, Holds, PROGRAMS, READ_GRACE, read_bounded};

/// The command for a `summary_command` setting: a command line split into words as a
/// shell would (no shell runs it). Its program is looked up on `path` (the `PATH`
/// variable) without running anything, unless it names a file (`~/bin/summarise`,
/// with `home` for `~`).
pub fn choose(
    setting: &str,
    path: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Command, NoCommand> {
    let setting = setting.trim();
    if setting.is_empty() {
        return Err(NoCommand::NotSet);
    }
    let words = shlex::split(setting).ok_or(NoCommand::BadCommand)?;
    let (first, args) = words.split_first().ok_or(NoCommand::BadCommand)?;
    let program = if first.contains('/') {
        let named = match (first.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => Path::new(home).join(rest),
            _ => PathBuf::from(first),
        };
        crate::audio::is_executable(&named).then_some(named)
    } else {
        crate::audio::find_on_path(first, path)
    }
    .ok_or(NoCommand::Missing)?;
    Ok(Command {
        program,
        args: args.to_vec(),
    })
}

/// [`choose`] with this process's `PATH` and `HOME`.
pub fn choose_here(setting: &str) -> Result<Command, NoCommand> {
    choose(
        setting,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref(),
    )
}

/// Runs the command of `request` on its text and tells `done` how it ended. Run it as
/// a task of its own. The command stops with the app (Ctrl-Z, `audio::hold_programs`),
/// and that while does not count against its time.
pub async fn run(request: Request, done: UnboundedSender<Done>) {
    run_with(request, done, &PROGRAMS).await;
}

/// [`run`], with the command held by `holds` (a test's own).
async fn run_with(request: Request, done: UnboundedSender<Done>, holds: &'static Holds) {
    let Request {
        id,
        command,
        input,
        mut stop,
    } = request;
    let outcome = match Running::start(&command) {
        Ok(mut running) => running.talk(input.as_bytes(), &mut stop, holds).await,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not start the summary command");
            Outcome::Failed(Failure::Start)
        }
    };
    tracing::debug!(?outcome, "summary command ended");
    let _ = done.send(Done { id, outcome });
}

/// A started command: a process group of its own ([`Group`]), killed with all it
/// started when this is dropped.
struct Running {
    group: Group,
}

impl Running {
    /// Starts the command: no shell, its input and output as pipes to here, nowhere
    /// to write errors, in a process group of its own (the terminal's keys do not
    /// reach it, and it is killed with all it starts), and set to be killed by the
    /// kernel when the thread that started it ends (see `audio::play`).
    fn start(command: &Command) -> io::Result<Self> {
        let mut start = std::process::Command::new(&command.program);
        start
            .args(&command.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        Ok(Self {
            group: Group::spawn(start)?,
        })
    }

    /// Gives the command its text, takes what it says, and waits for its end; all of
    /// it within [`TIME_LIMIT`] (a while it was held with the app not counted, see
    /// `holds`), and only until `stop` says so. The end of the command
    /// counts, not the end of its output: something it started and left behind can
    /// hold the output open for as long as it likes, and the summary is there all the
    /// same. Whatever happens, the command and what it started are gone and waited for
    /// afterwards.
    async fn talk(
        &mut self,
        input: &[u8],
        stop: &mut oneshot::Receiver<()>,
        holds: &'static Holds,
    ) -> Outcome {
        self.group.hold_with(holds);
        let stdin = self.group.take_stdin();
        let Some(mut stdout) = self.group.take_stdout() else {
            self.group.put_down().await;
            return Outcome::Failed(Failure::Start);
        };
        let group = &mut self.group;
        let work = async {
            let write = async {
                if let Some(mut stdin) = stdin {
                    // A command that does not read all of it is its own business.
                    let _ = stdin.write_all(input).await;
                    let _ = stdin.shutdown().await;
                }
            };
            let mut said = Vec::new();
            let mut status = None;
            let too_much = {
                let read = read_bounded(&mut stdout, &mut said, OUTPUT_MAX);
                // What it says decides: once that has ended (or is too much) the rest
                // of the text is not waited for. A command that echoes more than is
                // taken would otherwise stand still on its full pipe, and we on ours.
                tokio::pin!(write, read);
                let mut written = false;
                loop {
                    tokio::select! {
                        () = &mut write, if !written => written = true,
                        more = &mut read => break more,
                        // Waited for, what it left behind in its group is killed, so
                        // the output ends; what is still in the pipe is read. Something
                        // that left the group and holds the output is not waited for
                        // beyond this.
                        ended = group.wait() => {
                            status = Some(ended);
                            break tokio::time::timeout(READ_GRACE, &mut read)
                                .await
                                .unwrap_or(false);
                        }
                    }
                }
            };
            if too_much {
                return Outcome::Failed(Failure::TooMuch);
            }
            let status = match status {
                Some(status) => status,
                None => group.wait().await,
            };
            match status {
                Ok(status) if status.success() => {
                    clean(&said).map_or(Outcome::Failed(Failure::Empty), Outcome::Summary)
                }
                _ => Outcome::Failed(Failure::Exit),
            }
        };
        let outcome = tokio::select! {
            outcome = work => outcome,
            // A while the app was stopped (and the command with it) does not count.
            () = holds.limit(TIME_LIMIT) => Outcome::Failed(Failure::TimedOut),
            // Told to stop, or the app's end of it is gone.
            _ = stop => Outcome::Stopped,
        };
        // Killed if it still runs, with whatever it started and left behind in its
        // group, and waited for.
        self.group.put_down().await;
        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use tokio::sync::mpsc::unbounded_channel;

    const WAIT: Duration = Duration::from_secs(10);

    /// A fresh empty folder for one test, removed at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "matrix-rat-catchup-{name}-{}-{}",
                std::process::id(),
                crate::time::SystemTime::now()
                    .duration_since(crate::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, text: &str, mode: u32) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A summary command that is a shell script, read by `sh` (never executed
    /// itself): it notes its process number in `dir`, then does `body`.
    fn fake(dir: &Dir, body: &str) -> Command {
        let at = dir.0.display();
        let script = format!("echo $$ > '{at}/pid.new' && mv '{at}/pid.new' '{at}/pid'\n{body}\n");
        let file = dir.file("summarise.sh", &script, 0o644);
        Command::for_test(PathBuf::from("/bin/sh"), vec![file.display().to_string()])
    }

    async fn number(path: &Path) -> libc::pid_t {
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
        tokio::time::timeout(WAIT, wait)
            .await
            .expect("the command started")
    }

    /// Whether a process runs: it is there and not a zombie waiting to be reaped.
    fn alive(pid: libc::pid_t) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| !matches!(state, 'Z' | 'X'))
        })
    }

    fn reaped(pid: libc::pid_t) -> bool {
        !Path::new(&format!("/proc/{pid}")).exists()
    }

    async fn stops_running(pid: libc::pid_t) -> bool {
        let wait = async {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, wait).await.is_ok()
    }

    /// Runs `command` on `input` to its end.
    async fn outcome_of(command: Command, input: &str) -> Outcome {
        let (_stop, stopped) = oneshot::channel();
        let (done, mut answers) = unbounded_channel();
        let request = Request {
            id: 3,
            command,
            input: input.to_owned(),
            stop: stopped,
        };
        run(request, done).await;
        let answer = answers.recv().await.unwrap();
        assert_eq!(answer.id, 3);
        answer.outcome
    }

    #[tokio::test]
    async fn the_command_reads_the_text_and_its_answer_is_the_summary() {
        let dir = Dir::new("ok");
        // Counts what it was given, and says so.
        let command = fake(&dir, "lines=$(wc -l)\necho \"Summary of $lines lines\"");
        let outcome = outcome_of(command, "[10:00] Ann: one\n[10:01] Bob: two\n").await;
        assert_eq!(outcome, Outcome::Summary("Summary of 2 lines".to_owned()));
        let pid = number(&dir.0.join("pid")).await;
        assert!(reaped(pid), "the command was waited for");
    }

    #[tokio::test]
    async fn a_large_text_goes_through_without_a_deadlock() {
        let dir = Dir::new("large");
        // Echoes everything back while it reads: both pipes are busy at once.
        let input = "a line of text\n".repeat(2000);
        let outcome = tokio::time::timeout(WAIT, outcome_of(fake(&dir, "cat"), &input))
            .await
            .expect("no deadlock");
        let Outcome::Summary(text) = outcome else {
            panic!("{outcome:?}");
        };
        assert!(text.starts_with("a line of text\n"));
        assert!(text.ends_with("[The summary was longer; the rest is not shown.]"));
    }

    #[tokio::test]
    async fn a_command_that_echoes_more_than_is_taken_is_stopped_at_once() {
        let dir = Dir::new("echo-flood");
        // Far more than both pipes hold and than a summary may be: `cat` stands
        // still on its output while we still write to it.
        let input = "a line of text that is echoed\n".repeat(10_000);
        assert!(input.len() > 4 * OUTPUT_MAX);
        let outcome = tokio::time::timeout(WAIT, outcome_of(fake(&dir, "cat"), &input))
            .await
            .expect("no deadlock");
        assert_eq!(outcome, Outcome::Failed(Failure::TooMuch));
        let pid = number(&dir.0.join("pid")).await;
        assert!(reaped(pid));
    }

    #[tokio::test]
    async fn an_error_an_empty_answer_and_a_missing_program_are_told_apart() {
        let dir = Dir::new("fail");
        let failed = outcome_of(fake(&dir, "echo 'half a summary'\nexit 3"), "text\n").await;
        assert_eq!(failed, Outcome::Failed(Failure::Exit));
        let silent = outcome_of(fake(&dir, "cat > /dev/null"), "text\n").await;
        assert_eq!(silent, Outcome::Failed(Failure::Empty));
        // It does not read what it is given: that is no failure of ours.
        let deaf = outcome_of(fake(&dir, "echo done"), &"x\n".repeat(100_000)).await;
        assert_eq!(deaf, Outcome::Summary("done".to_owned()));
        let missing = Command::for_test(dir.0.join("no-such-program"), Vec::new());
        assert_eq!(
            outcome_of(missing, "text\n").await,
            Outcome::Failed(Failure::Start)
        );
    }

    #[tokio::test]
    async fn a_command_that_says_too_much_is_stopped() {
        let dir = Dir::new("flood");
        let command = fake(
            &dir,
            "cat > /dev/null\nwhile :; do echo flooding the pipe; done",
        );
        let outcome = tokio::time::timeout(WAIT, outcome_of(command, "text\n"))
            .await
            .expect("it is stopped");
        assert_eq!(outcome, Outcome::Failed(Failure::TooMuch));
        let pid = number(&dir.0.join("pid")).await;
        assert!(reaped(pid));
    }

    /// A6-12: the command ends, but something it started keeps its output open. Its
    /// summary counts, at once; before, it was read to the end of the output, which
    /// came only with the time limit (three minutes), and the summary was thrown away.
    #[tokio::test]
    async fn a_command_that_leaves_something_holding_its_output_still_brings_its_summary() {
        let dir = Dir::new("left-open");
        let child = dir.0.join("child");
        let body = format!(
            "cat > /dev/null\nsleep 600 &\necho $! > '{}'\necho 'the summary'",
            child.display()
        );
        let started = crate::time::Instant::now();
        let outcome = tokio::time::timeout(WAIT, outcome_of(fake(&dir, &body), "text\n"))
            .await
            .expect("not held up by what it left behind");
        assert_eq!(outcome, Outcome::Summary("the summary".to_owned()));
        assert!(started.elapsed() < WAIT);
        let left = number(&child).await;
        assert!(stops_running(left).await, "what it left behind is gone");
        let pid = number(&dir.0.join("pid")).await;
        assert!(reaped(pid), "the command was waited for");
    }

    /// A6-11: Ctrl-Z stops the app, and the summary command with it (in a process
    /// group of its own the terminal's stop does not reach it). Before, it went on
    /// working while the app was stopped.
    #[tokio::test]
    async fn the_command_stops_with_the_app() {
        static OWN: Holds = Holds::new();
        let dir = Dir::new("hold");
        let (_stop, stopped) = oneshot::channel();
        let (done, mut answers) = unbounded_channel();
        let request = Request {
            id: 8,
            command: fake(&dir, "cat > /dev/null\nsleep 1\necho caught up"),
            input: "text\n".to_owned(),
            stop: stopped,
        };
        let task = tokio::spawn(run_with(request, done, &OWN));
        let pid = number(&dir.0.join("pid")).await;
        OWN.hold(true);
        assert!(
            crate::audio::becomes(pid, |state| state == Some('T')).await,
            "the command stopped"
        );
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(answers.try_recv().is_err(), "nothing ended meanwhile");
        OWN.hold(false);
        let answer = tokio::time::timeout(WAIT, answers.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer.outcome, Outcome::Summary("caught up".to_owned()));
        task.await.unwrap();
        assert!(reaped(pid));
    }

    #[tokio::test]
    async fn stopping_kills_the_command_and_what_it_started_and_waits_for_it() {
        let dir = Dir::new("stop");
        let child = dir.0.join("child");
        let body = format!("sleep 60 &\necho $! > '{}'\nwait", child.display());
        let (stop, stopped) = oneshot::channel();
        let (done, mut answers) = unbounded_channel();
        let request = Request {
            id: 4,
            command: fake(&dir, &body),
            input: "text\n".to_owned(),
            stop: stopped,
        };
        let task = tokio::spawn(run(request, done));
        let pid = number(&dir.0.join("pid")).await;
        let started = number(&child).await;
        assert!(alive(pid) && alive(started));
        stop.send(()).unwrap();
        let answer = tokio::time::timeout(WAIT, answers.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer.outcome, Outcome::Stopped);
        task.await.unwrap();
        assert!(reaped(pid), "the command was waited for");
        assert!(stops_running(started).await, "what it started is gone too");
    }

    #[tokio::test]
    async fn the_app_going_away_and_a_dropped_task_leave_no_command() {
        let dir = Dir::new("drop");
        let (stop, stopped) = oneshot::channel::<()>();
        let (done, mut answers) = unbounded_channel();
        let request = Request {
            id: 5,
            command: fake(&dir, "exec sleep 60"),
            input: String::new(),
            stop: stopped,
        };
        let task = tokio::spawn(run(request, done));
        let pid = number(&dir.0.join("pid")).await;
        assert!(alive(pid));
        drop(stop);
        let answer = tokio::time::timeout(WAIT, answers.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer.outcome, Outcome::Stopped);
        task.await.unwrap();
        assert!(reaped(pid));

        let other = Dir::new("abort");
        let (_stop, stopped) = oneshot::channel::<()>();
        let (done, _answers) = unbounded_channel();
        let request = Request {
            id: 6,
            command: fake(&other, "exec sleep 60"),
            input: String::new(),
            stop: stopped,
        };
        let task = tokio::spawn(run(request, done));
        let pid = number(&other.0.join("pid")).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(stops_running(pid).await);
    }

    #[test]
    fn the_setting_is_a_command_line_found_without_running_it() {
        let dir = Dir::new("choose");
        let mark = dir.0.join("ran");
        dir.file(
            "summarise",
            &format!("#!/bin/sh\ntouch '{}'\n", mark.display()),
            0o755,
        );
        dir.file("not-a-program", "text", 0o644);
        let path = Some(dir.0.as_os_str());
        let home = Some(dir.0.as_os_str());

        let command = choose("summarise --model 'my model' -q", path, home).unwrap();
        assert_eq!(command.program, dir.0.join("summarise"));
        assert_eq!(command.args, ["--model", "my model", "-q"]);
        assert_eq!(command.name(), "summarise");
        assert_eq!(
            choose("~/summarise", None, home).unwrap().program,
            dir.0.join("summarise")
        );

        assert_eq!(choose("", path, home), Err(NoCommand::NotSet));
        assert_eq!(choose("   ", path, home), Err(NoCommand::NotSet));
        assert_eq!(
            choose("summarise 'open", path, home),
            Err(NoCommand::BadCommand)
        );
        assert_eq!(choose("no-such-thing", path, home), Err(NoCommand::Missing));
        assert_eq!(choose("not-a-program", path, home), Err(NoCommand::Missing));
        assert_eq!(choose("summarise", None, home), Err(NoCommand::Missing));
        // A shell's ways mean nothing: they are words for the program.
        let piped = choose("summarise | tee /tmp/x; rm -rf ~", path, home).unwrap();
        assert_eq!(piped.args, ["|", "tee", "/tmp/x;", "rm", "-rf", "~"]);
        assert!(!mark.exists(), "nothing was run");
    }
}
