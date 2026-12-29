//! The programs of a run on this machine, one after the other ([`child::run`]).

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{Command, Done, Failure, Output, Request, Step};
use crate::child::{self, PROGRAMS, Program, Ran};

/// Runs the programs of `request` and tells `events` how it went. Run it as a task of
/// its own. The programs stop with the app (Ctrl-Z), and that while does not count
/// against their time.
pub async fn run(request: Request, events: UnboundedSender<Done>) {
    let Request {
        id,
        steps,
        files,
        mut cancel,
    } = request;
    let mut result = Err(Failure::Start);
    for step in steps {
        result = run_step(step, &mut cancel).await;
        if result.is_err() {
            break;
        }
    }
    tracing::debug!(ok = result.is_ok(), "a program run for a message ended");
    // The files are gone before the app hears of the end.
    drop(files);
    let _ = events.send(Done { id, result });
}

async fn run_step(step: Step, cancel: &mut oneshot::Receiver<()>) -> Result<Output, Failure> {
    let Step {
        command,
        time,
        max_output,
    } = step;
    let Command {
        program,
        args,
        env,
        stdin,
    } = command;
    let mut command = std::process::Command::new(program);
    command.args(args).envs(env);
    let program = Program {
        command,
        input: stdin,
        output: Some(max_output),
    };
    // A word, or the app gone: both mean stop.
    let stop = async {
        let _ = cancel.await;
    };
    let text = |wrote: Vec<u8>, truncated| Output {
        text: String::from_utf8_lossy(&wrote).into_owned(),
        truncated,
    };
    match child::run(program, PROGRAMS.limit(time), stop).await {
        Ran::Ended {
            code: Some(0),
            wrote,
        } => Ok(text(wrote, false)),
        // The start of a long text is a text.
        Ran::TooMuch(taken) => Ok(text(taken, true)),
        Ran::NotStarted(_) => Err(Failure::Start),
        Ran::Ended { code, .. } => Err(Failure::Exit(code)),
        Ran::TimedOut => Err(Failure::TimedOut),
        Ran::Stopped => Err(Failure::Cancelled),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

    use super::*;
    use crate::audio::TempAudio;
    use crate::child::testing::{WAIT, alive, ended, number, reaped};
    use crate::textcmd::MAX_OUTPUT;
    use crate::textcmd::tests::{Dir, LONG, step};

    /// Starts the steps as a task: its handle, the app's end to cancel with, and where
    /// the answer comes.
    fn start(
        steps: Vec<Step>,
        files: Vec<TempAudio>,
    ) -> (
        tokio::task::JoinHandle<()>,
        oneshot::Sender<()>,
        UnboundedReceiver<Done>,
    ) {
        let (cancel, cancelled) = oneshot::channel();
        let (events, done) = unbounded_channel();
        let request = Request {
            id: 7,
            steps,
            files,
            cancel: cancelled,
        };
        (tokio::spawn(run(request, events)), cancel, done)
    }

    async fn outcome(done: &mut UnboundedReceiver<Done>) -> Result<Output, Failure> {
        let done = tokio::time::timeout(WAIT, done.recv())
            .await
            .expect("an answer in time")
            .expect("the task answers");
        assert_eq!(done.id, 7);
        done.result
    }

    async fn text_of(command: Command) -> Result<String, Failure> {
        let (task, _cancel, mut done) = start(vec![step(command)], Vec::new());
        let result = outcome(&mut done).await;
        task.await.unwrap();
        result.map(|output| {
            assert!(!output.truncated);
            output.text
        })
    }

    #[tokio::test]
    async fn the_text_is_what_the_program_writes_given_its_arguments_input_and_environment() {
        let dir = Dir::new("text");
        let mut command = dir.script(
            "echo",
            "printf '%s|' \"$@\"\nprintf '%s|' \"$MATRIX_RAT_TEST\"\ncat\necho gone >&2",
        );
        command.args.push("a b".into());
        command.args.push("; rm -rf ~".into());
        command.env.push(("MATRIX_RAT_TEST", "to here".to_owned()));
        command.stdin = Some("fed text\n".as_bytes().to_vec());
        // No shell reads the arguments, and what goes to its errors is not text.
        assert_eq!(
            text_of(command).await.unwrap(),
            "a b|; rm -rf ~|to here|fed text\n"
        );
        let pid = number(&dir.0.join("echo.pid")).await;
        assert!(reaped(pid), "the program was waited for");

        // Nothing to read where nothing is fed: the end of input at once.
        let command = dir.script("empty", "cat\necho end");
        assert_eq!(text_of(command).await.unwrap(), "end\n");
    }

    #[tokio::test]
    async fn output_beyond_the_bound_is_cut_and_the_program_killed() {
        let dir = Dir::new("bound");
        let command = dir.script("yes", "exec yes 0123456789");
        let (task, _cancel, mut done) = start(
            vec![Step {
                command,
                time: LONG,
                max_output: 1000,
            }],
            Vec::new(),
        );
        let output = outcome(&mut done).await.unwrap();
        task.await.unwrap();
        assert!(output.truncated);
        assert_eq!(output.text.len(), 1000);
        assert!(output.text.starts_with("0123456789\n0123"));
        let pid = number(&dir.0.join("yes.pid")).await;
        assert!(reaped(pid));
        // Exactly the bound is not too much.
        let command = dir.script("fits", "printf 12345");
        let (task, _cancel, mut done) = start(
            vec![Step {
                command,
                time: LONG,
                max_output: 5,
            }],
            Vec::new(),
        );
        let output = outcome(&mut done).await.unwrap();
        task.await.unwrap();
        assert_eq!((output.text.as_str(), output.truncated), ("12345", false));
    }

    #[tokio::test]
    async fn a_program_that_fails_or_is_not_there_brings_no_text() {
        let dir = Dir::new("fail");
        let command = dir.script("three", "echo half a text\nexit 3");
        assert_eq!(text_of(command).await, Err(Failure::Exit(Some(3))));
        let command = dir.script("killed", "kill -9 $$");
        assert_eq!(text_of(command).await, Err(Failure::Exit(None)));
        let missing = Command {
            program: dir.0.join("no-such-program"),
            args: Vec::new(),
            env: Vec::new(),
            stdin: Some(b"text".to_vec()),
        };
        assert_eq!(text_of(missing).await, Err(Failure::Start));
        // Nothing to run at all.
        let (task, _cancel, mut done) = start(Vec::new(), Vec::new());
        assert_eq!(outcome(&mut done).await, Err(Failure::Start));
        task.await.unwrap();
    }

    #[tokio::test]
    async fn the_time_limit_kills_the_program_and_what_it_started() {
        let dir = Dir::new("time");
        let child = dir.0.join("child");
        let body = format!("sleep 60 &\necho $! > '{}'\nwait", child.display());
        let command = dir.script("slow", &body);
        let (task, _cancel, mut done) = start(
            vec![Step {
                command,
                time: Duration::from_millis(400),
                max_output: MAX_OUTPUT,
            }],
            Vec::new(),
        );
        let pid = number(&dir.0.join("slow.pid")).await;
        let started = number(&child).await;
        assert_eq!(outcome(&mut done).await, Err(Failure::TimedOut));
        task.await.unwrap();
        assert!(reaped(pid), "the program was waited for");
        assert!(ended(started).await, "what it started is gone too");
    }

    #[tokio::test]
    async fn cancelling_or_the_app_going_away_stops_it() {
        let dir = Dir::new("cancel");
        let sound = TempAudio::create(&dir.0.join("audio"), Some("audio/ogg"), b"OggS").unwrap();
        let path = sound.path().to_owned();
        let (task, cancel, mut done) =
            start(vec![step(dir.script("one", "exec sleep 60"))], vec![sound]);
        let pid = number(&dir.0.join("one.pid")).await;
        assert!(alive(pid) && path.exists());
        cancel.send(()).unwrap();
        assert_eq!(outcome(&mut done).await, Err(Failure::Cancelled));
        task.await.unwrap();
        assert!(reaped(pid));
        assert!(!path.exists(), "the file is removed");

        // The app's end dropped, not a word said.
        let (task, cancel, mut done) =
            start(vec![step(dir.script("two", "exec sleep 60"))], Vec::new());
        let pid = number(&dir.0.join("two.pid")).await;
        drop(cancel);
        assert_eq!(outcome(&mut done).await, Err(Failure::Cancelled));
        task.await.unwrap();
        assert!(reaped(pid));
    }

    #[tokio::test]
    async fn a_dropped_task_leaves_no_program() {
        let dir = Dir::new("abort");
        let sound = TempAudio::create(&dir.0.join("audio"), None, b"x").unwrap();
        let path = sound.path().to_owned();
        let (task, _cancel, _done) =
            start(vec![step(dir.script("left", "exec sleep 60"))], vec![sound]);
        let pid = number(&dir.0.join("left.pid")).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(ended(pid).await);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn steps_run_in_order_and_stop_at_the_first_that_fails() {
        let dir = Dir::new("steps");
        let made = dir.0.join("made");
        let first = dir.script(
            "first",
            &format!("echo converted > '{}'\necho not the text", made.display()),
        );
        let second = dir.script("second", &format!("cat '{}'", made.display()));
        let sound = TempAudio::create(&dir.0.join("audio"), None, b"x").unwrap();
        let path = sound.path().to_owned();
        let (task, _cancel, mut done) = start(vec![step(first), step(second)], vec![sound]);
        // The text is the last program's.
        assert_eq!(outcome(&mut done).await.unwrap().text, "converted\n");
        task.await.unwrap();
        assert!(!path.exists(), "the files go when the run has ended");

        let mark = dir.0.join("ran");
        let first = dir.script("bad", "exit 1");
        let second = dir.script("never", &format!("touch '{}'", mark.display()));
        let (task, _cancel, mut done) = start(vec![step(first), step(second)], Vec::new());
        assert_eq!(outcome(&mut done).await, Err(Failure::Exit(Some(1))));
        task.await.unwrap();
        assert!(!mark.exists(), "the second was not started");
    }
}
