//! The summary command on this machine: from the setting to a program, and from a text to
//! its summary ([`child::run`]).

use std::ffi::OsStr;

use tokio::sync::mpsc::UnboundedSender;

use super::{Command, Done, Failure, NoCommand, OUTPUT_MAX, Outcome, Request, TIME_LIMIT, clean};
use crate::child::{self, BadCommand, PROGRAMS, Program, Ran};

/// The command for a `summary_command` setting, a command line of the user's
/// ([`child::command_line`]).
pub fn choose(
    setting: &str,
    path: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Command, NoCommand> {
    if setting.trim().is_empty() {
        return Err(NoCommand::NotSet);
    }
    match child::command_line(setting, path, home) {
        Ok((program, args)) => Ok(Command { program, args }),
        Err(BadCommand::Unreadable) => Err(NoCommand::BadCommand),
        Err(BadCommand::Missing) => Err(NoCommand::Missing),
    }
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
/// a task of its own. The command stops with the app (Ctrl-Z), and that while does not
/// count against its time.
pub async fn run(request: Request, done: UnboundedSender<Done>) {
    let Request {
        id,
        command: Command { program, args },
        input,
        stop,
    } = request;
    let mut command = std::process::Command::new(program);
    command.args(args);
    let program = Program {
        command,
        input: Some(input.into_bytes()),
        output: Some(OUTPUT_MAX),
    };
    // Told to stop, or the app's end of it is gone.
    let stop = async {
        let _ = stop.await;
    };
    let outcome = match child::run(program, PROGRAMS.limit(TIME_LIMIT), stop).await {
        Ran::Ended {
            code: Some(0),
            wrote,
        } => clean(&wrote).map_or(Outcome::Failed(Failure::Empty), Outcome::Summary),
        // The start of a summary that is far too long is no summary.
        Ran::TooMuch(_) => Outcome::Failed(Failure::TooMuch),
        Ran::NotStarted(_) => Outcome::Failed(Failure::Start),
        Ran::Ended { .. } => Outcome::Failed(Failure::Exit),
        Ran::TimedOut => Outcome::Failed(Failure::TimedOut),
        Ran::Stopped => Outcome::Stopped,
    };
    tracing::debug!(?outcome, "summary command ended");
    let _ = done.send(Done { id, outcome });
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tokio::sync::mpsc::unbounded_channel;
    use tokio::sync::oneshot;

    use super::*;
    use crate::child::testing::{WAIT, alive, ended, notes_its_number, number, reaped};
    use crate::textcmd::tests::Dir;

    /// A summary command that is a shell script, read by `sh` (never executed
    /// itself): it notes its process number in `dir`, then does `body`.
    fn fake(dir: &Dir, body: &str) -> Command {
        let noted = notes_its_number(&dir.0.join("pid"));
        let script = format!("{noted}\n{body}\n");
        let file = dir.file("summarise.sh", &script, 0o644);
        Command::for_test(PathBuf::from("/bin/sh"), vec![file.display().to_string()])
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
        let dir = Dir::new("summary-ok");
        // Counts what it was given, and says so.
        let command = fake(&dir, "lines=$(wc -l)\necho \"Summary of $lines lines\"");
        let outcome = outcome_of(command, "[10:00] Ann: one\n[10:01] Bob: two\n").await;
        assert_eq!(outcome, Outcome::Summary("Summary of 2 lines".to_owned()));
        let pid = number(&dir.0.join("pid")).await;
        assert!(reaped(pid), "the command was waited for");
    }

    #[tokio::test]
    async fn an_error_an_empty_answer_and_a_missing_program_are_told_apart() {
        let dir = Dir::new("summary-fail");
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
        let dir = Dir::new("summary-flood");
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

    #[tokio::test]
    async fn stopping_kills_the_command_and_what_it_started_and_waits_for_it() {
        let dir = Dir::new("summary-stop");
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
        assert!(ended(started).await, "what it started is gone too");
    }

    #[tokio::test]
    async fn the_app_going_away_and_a_dropped_task_leave_no_command() {
        let dir = Dir::new("summary-drop");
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

        let other = Dir::new("summary-abort");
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
        assert!(ended(pid).await);
    }

    #[test]
    fn the_setting_is_a_command_line_found_without_running_it() {
        let dir = Dir::new("summary-choose");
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
