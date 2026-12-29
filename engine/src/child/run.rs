//! Running a program to its end: it is given something (or nothing), writes an answer and
//! ends, all of it within a time and a size.
//!
//! What it is given and what it answers is often a message's text: none of it is ever
//! logged, and [`Ran`] prints none of it. What it says of errors goes nowhere, as that
//! could name a file or repeat the text.

use std::fmt;
use std::future::Future;
use std::io;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdout;

use super::{Group, Limit};

/// How long the rest of a program's output is read for once it has ended: something it
/// started and left behind may hold the output open for as long as it likes.
const READ_GRACE: Duration = Duration::from_millis(500);

/// A program to run to its end.
pub(crate) struct Program {
    /// The program with its arguments and its environment. What it reads and writes is
    /// set by [`run`].
    pub command: std::process::Command,
    /// What it reads; `None`: nothing (`/dev/null`).
    pub input: Option<Vec<u8>>,
    /// The most bytes taken of what it writes: with one more, it is stopped. `None`:
    /// nobody wants what it writes (`/dev/null`).
    pub output: Option<usize>,
}

/// What became of a program. Whatever it was, the program is gone and waited for, and so
/// is what it started.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Ran {
    /// It could not be started.
    NotStarted(io::ErrorKind),
    /// It ended by itself: its exit code (`None`: a signal ended it), and what it wrote.
    Ended { code: Option<i32>, wrote: Vec<u8> },
    /// It wrote more than is taken: that much of it.
    TooMuch(Vec<u8>),
    /// Its time was over.
    TimedOut,
    /// It was told to stop.
    Stopped,
}

/// Hand-written: what a program writes can be a message's text.
impl fmt::Debug for Ran {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ran::NotStarted(why) => write!(f, "NotStarted({why:?})"),
            Ran::Ended { code, wrote } => write!(f, "Ended({code:?}, {} bytes)", wrote.len()),
            Ran::TooMuch(taken) => write!(f, "TooMuch({} bytes)", taken.len()),
            Ran::TimedOut => f.write_str("TimedOut"),
            Ran::Stopped => f.write_str("Stopped"),
        }
    }
}

impl Ran {
    /// What the program wrote, if it ended well (exit code 0) and within its limits.
    pub fn answer(self) -> Option<Vec<u8>> {
        match self {
            Ran::Ended {
                code: Some(0),
                wrote,
            } => Some(wrote),
            Ran::Ended { .. }
            | Ran::NotStarted(_)
            | Ran::TooMuch(_)
            | Ran::TimedOut
            | Ran::Stopped => None,
        }
    }

    /// It ended well, having written this.
    #[cfg(test)]
    pub fn well(wrote: impl Into<Vec<u8>>) -> Self {
        Ran::Ended {
            code: Some(0),
            wrote: wrote.into(),
        }
    }
}

/// Runs `program` until it ends, writes too much, `limit` is over or `stop` ends,
/// whichever comes first; if `stop` has ended already, it is not started. It stops with
/// the app (Ctrl-Z), held by what `limit` is of, and that while does not count.
///
/// The end of the program counts, not the end of its output: something it started and
/// left behind can hold the output open for as long as it likes, and what the program
/// wrote is there all the same.
///
/// Can be dropped at any moment: the program is killed then, with all it started.
pub(crate) async fn run(program: Program, limit: Limit, stop: impl Future<Output = ()>) -> Ran {
    let Program {
        mut command,
        input,
        output,
    } = program;
    let mut stop = std::pin::pin!(stop);
    if crate::wakers::now(stop.as_mut()).await.is_some() {
        return Ran::Stopped;
    }
    let piped_if = |wanted| {
        if wanted {
            Stdio::piped()
        } else {
            Stdio::null()
        }
    };
    command
        .stdin(piped_if(input.is_some()))
        .stdout(piped_if(output.is_some()))
        .stderr(Stdio::null());
    let mut group = match Group::spawn_held_by(command, limit.holds()) {
        Ok(group) => group,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not start a program");
            return Ran::NotStarted(err.kind());
        }
    };
    let ran = tokio::select! {
        biased;
        () = &mut stop => Ran::Stopped,
        ran = talk(&mut group, input, output) => ran,
        () = limit.over() => Ran::TimedOut,
    };
    // Killed if it still runs, with all it started, and waited for: no zombie stays.
    group.put_down().await;
    ran
}

/// Feeds the program `input` and reads what it writes, both at once (a program that
/// writes before it has read everything must not stop us, nor we it), and waits for its
/// end. It still runs if it wrote too much.
async fn talk(group: &mut Group, input: Option<Vec<u8>>, output: Option<usize>) -> Ran {
    let stdin = group.take_stdin();
    let feed = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            // A program that does not read all of it is no error by itself: its exit
            // code says how it went.
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        }
        // Dropped here: the program sees the end of its input.
    };
    let mut wrote = Vec::new();
    let mut end = None;
    let too_much = match group.take_stdout().zip(output) {
        None => {
            // Nothing to read: its end is waited for below, once it was fed.
            tokio::select! {
                () = feed => {}
                ended = group.wait() => end = Some(ended),
            }
            false
        }
        Some((mut stdout, max)) => {
            let read = read_bounded(&mut stdout, &mut wrote, max);
            tokio::pin!(feed, read);
            let mut fed = false;
            loop {
                tokio::select! {
                    // Its output decides: once that has ended (or is too much) the rest of
                    // the input is not waited for. A program that echoes more than is taken
                    // would otherwise stand still on its full pipe, and we on ours.
                    more = &mut read => break more,
                    () = &mut feed, if !fed => fed = true,
                    // Waited for, what it left behind in its group is killed, so the
                    // output ends; what is still in the pipe is read. Something that left
                    // the group and holds the output is not waited for beyond this.
                    ended = group.wait() => {
                        end = Some(ended);
                        break tokio::time::timeout(READ_GRACE, &mut read)
                            .await
                            .unwrap_or(false);
                    }
                }
            }
            // What was not fed by now never is: the pipe closes with this block.
        }
    };
    if too_much {
        return Ran::TooMuch(wrote);
    }
    let ended = match end {
        Some(ended) => ended,
        None => group.wait().await,
    };
    Ran::Ended {
        code: ended.ok().and_then(|status| status.code()),
        wrote,
    }
}

/// Reads into `kept` until the end or until more than `max` bytes came: at most `max`
/// bytes are kept; whether there was more. What was read so far stays in `kept` if
/// this is given up.
async fn read_bounded(from: &mut ChildStdout, kept: &mut Vec<u8>, max: usize) -> bool {
    let mut buffer = [0u8; 8192];
    loop {
        match from.read(&mut buffer).await {
            Ok(0) | Err(_) => return false,
            Ok(count) => {
                let room = max.saturating_sub(kept.len());
                if count > room {
                    kept.extend_from_slice(&buffer[..room]);
                    return true;
                }
                kept.extend_from_slice(&buffer[..count]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::pending;
    use std::path::Path;

    use tokio::sync::oneshot;

    use super::*;
    use crate::child::testing::{
        WAIT, becomes, ended, notes_its_number, number, reaped, waits_for,
    };
    use crate::child::{Holds, PROGRAMS};
    use crate::time::Instant;
    use crate::upload::tests::Scratch;

    const LONG: Duration = Duration::from_secs(600);

    /// A shell that does `script`; what it writes is wanted, up to 1000 bytes.
    fn sh(script: &str) -> Program {
        let mut command = std::process::Command::new("sh");
        command.args(["-c", script]);
        Program {
            command,
            input: None,
            output: Some(1000),
        }
    }

    /// Runs `program` with all the time it wants.
    async fn ran(program: Program) -> Ran {
        tokio::time::timeout(WAIT, run(program, PROGRAMS.limit(LONG), pending()))
            .await
            .expect("it is not held up")
    }

    #[tokio::test]
    async fn the_answer_is_what_the_program_writes_given_its_words_and_its_input() {
        // No shell reads the words, and nothing in them is expanded.
        let mut command = std::process::Command::new("printf");
        command.args(["%s|", "$HOME", "a b"]);
        let program = Program {
            command,
            input: None,
            output: Some(100),
        };
        assert_eq!(ran(program).await, Ran::well(b"$HOME|a b|"));
        let program = Program {
            input: Some(b"fed text\n".to_vec()),
            ..sh("cat; echo lost >&2")
        };
        assert_eq!(ran(program).await, Ran::well(b"fed text\n"));
        // Nothing to read where nothing is fed: the end of input at once.
        assert_eq!(ran(sh("cat; echo end")).await, Ran::well(b"end\n"));
    }

    #[tokio::test]
    async fn how_a_program_fails_is_told_apart() {
        assert_eq!(
            ran(sh("echo half; exit 3")).await,
            Ran::Ended {
                code: Some(3),
                wrote: b"half\n".to_vec()
            }
        );
        let killed = Ran::Ended {
            code: None,
            wrote: Vec::new(),
        };
        assert_eq!(ran(sh("kill -9 $$")).await, killed);
        let missing = Program {
            command: std::process::Command::new("/nonexistent/tool"),
            input: Some(b"text".to_vec()),
            output: Some(100),
        };
        assert_eq!(ran(missing).await, Ran::NotStarted(io::ErrorKind::NotFound));
        assert_eq!(Ran::well(b"yes").answer().as_deref(), Some(&b"yes"[..]));
        assert_eq!(killed.answer(), None);
        assert_eq!(Ran::TooMuch(b"much".to_vec()).answer(), None);
    }

    #[tokio::test]
    async fn feeding_and_reading_do_not_wait_for_each_other() {
        // More than a pipe holds, in both directions at once.
        let big = vec![b'x'; 4 << 20];
        let fed = |script| Program {
            input: Some(big.clone()),
            output: Some(8 << 20),
            ..sh(script)
        };
        assert_eq!(ran(fed("cat")).await, Ran::well(big.clone()));
        // A program that reads none of it and ends: its word counts.
        assert_eq!(ran(fed("echo done")).await, Ran::well(b"done\n"));
        // One that writes first and reads later is fed all the same.
        let Ran::Ended { code, wrote } = ran(fed("echo first; sleep 0.2; wc -c")).await else {
            panic!("it ended");
        };
        let wrote = String::from_utf8(wrote).unwrap();
        assert_eq!(code, Some(0));
        assert!(wrote.starts_with("first\n") && wrote.trim_end().ends_with("4194304"));
    }

    #[tokio::test]
    async fn a_program_that_writes_too_much_is_stopped_at_once() {
        let of_zeros = |count: &str| sh(&format!("head -c {count} /dev/zero"));
        // Exactly as much as is taken is not too much.
        assert_eq!(ran(of_zeros("1000")).await, Ran::well([0; 1000]));
        assert_eq!(ran(of_zeros("1001")).await, Ran::TooMuch(vec![0; 1000]));
        // Without an end; and one that stands still on its full pipe while it is fed.
        let dir = Scratch::new("child-much");
        let pid = dir.0.join("pid");
        let endless = sh(&format!("{}\nexec yes", notes_its_number(&pid)));
        assert_eq!(ran(endless).await, Ran::TooMuch(b"y\n".repeat(500)));
        assert!(reaped(number(&pid).await), "it was waited for");
        let echoing = Program {
            input: Some(vec![b'x'; 4 << 20]),
            ..sh("cat")
        };
        assert_eq!(ran(echoing).await, Ran::TooMuch(vec![b'x'; 1000]));
    }

    /// The program ends, but something it started holds its output, or does not even have
    /// one: its answer counts at once, and what it left behind is killed.
    #[tokio::test]
    async fn what_a_program_leaves_behind_goes_with_it_and_holds_nothing_up() {
        let dir = Scratch::new("child-left");
        for (at, output, code) in [(0, Some(1000), 0), (1, Some(1000), 3), (2, None, 0)] {
            let left = dir.0.join(format!("left-{at}"));
            let script = format!(
                "sleep 600 &\necho $! > '{}'\necho good\nexit {code}",
                left.display()
            );
            let program = Program {
                output,
                ..sh(&script)
            };
            let wrote = if output.is_some() { "good\n" } else { "" };
            assert_eq!(
                ran(program).await,
                Ran::Ended {
                    code: Some(code),
                    wrote: wrote.into()
                }
            );
            assert!(ended(number(&left).await).await, "what it started is gone");
        }
    }

    /// A shell that notes its number and that of something it starts, and waits.
    fn waits(pid: &Path, started: &Path) -> Program {
        sh(&format!(
            "sleep 600 &\necho $! > '{}'\n{}\nwait",
            started.display(),
            notes_its_number(pid)
        ))
    }

    #[tokio::test]
    async fn a_program_past_its_time_or_told_to_stop_is_killed_with_what_it_started() {
        let dir = Scratch::new("child-ended");
        let (pid, started) = (dir.0.join("pid"), dir.0.join("started"));
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(run(
            waits(&pid, &started),
            PROGRAMS.limit(LONG),
            async move {
                let _ = stopped.await;
            },
        ));
        let (first, second) = (number(&pid).await, number(&started).await);
        drop(stop);
        assert_eq!(task.await.unwrap(), Ran::Stopped);
        assert!(reaped(first), "it was waited for");
        assert!(ended(second).await, "what it started is gone too");

        // Silent, writing and then hanging, its output closed and hanging: all the same.
        for script in ["", "printf abc", "exec >&-"] {
            let hangs = sh(&format!("{script}\nexec sleep 600"));
            let limit = PROGRAMS.limit(Duration::from_millis(200));
            assert_eq!(run(hangs, limit, pending()).await, Ran::TimedOut);
        }
    }

    /// One that cannot be started shows it: were it tried, that would be the answer.
    #[tokio::test]
    async fn a_program_told_to_stop_beforehand_is_not_started() {
        let program = Program {
            command: std::process::Command::new("/nonexistent/tool"),
            input: None,
            output: None,
        };
        let stop = std::future::ready(());
        assert_eq!(run(program, PROGRAMS.limit(LONG), stop).await, Ran::Stopped);
    }

    #[tokio::test]
    async fn a_program_stops_with_the_app_and_goes_on_with_it() {
        static OWN: Holds = Holds::new();
        let dir = Scratch::new("child-hold");
        let (pid, started, go) = (dir.0.join("pid"), dir.0.join("started"), dir.0.join("go"));
        let script = format!(
            "({}) &\necho $! > '{}'\n{}\nwait\necho there",
            waits_for(&go),
            started.display(),
            notes_its_number(&pid)
        );
        let task = tokio::spawn(run(sh(&script), OWN.limit(LONG), pending()));
        let (first, second) = (number(&pid).await, number(&started).await);
        OWN.hold(true);
        let stopped = |state| state == Some('T');
        assert!(becomes(first, stopped).await, "the program stopped");
        assert!(becomes(second, stopped).await, "and what it started");
        // It could end now, and does not.
        std::fs::write(&go, "").unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!task.is_finished());
        OWN.hold(false);
        assert_eq!(task.await.unwrap(), Ran::well(b"there\n"));
        assert_eq!(OWN.len(), 0);
    }

    /// The end of the app drops the runtime with the task in it. Nothing of the program
    /// stays, and the end does not wait for it, however long it would go on.
    #[test]
    fn the_end_of_the_app_takes_a_program_that_hangs_with_it() {
        let dir = Scratch::new("child-quit");
        let (pid, started) = (dir.0.join("pid"), dir.0.join("started"));
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.spawn(run(waits(&pid, &started), PROGRAMS.limit(LONG), pending()));
        let (first, second) =
            runtime.block_on(async { (number(&pid).await, number(&started).await) });
        let quitting = Instant::now();
        drop(runtime);
        assert!(quitting.elapsed() < LONG / 2);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        assert!(runtime.block_on(async { ended(first).await && ended(second).await }));
    }

    #[test]
    fn what_a_program_wrote_is_not_in_debug_output() {
        let shown = format!(
            "{:?} {:?}",
            Ran::well(b"secret"),
            Ran::TooMuch(b"secret".into())
        );
        assert_eq!(shown, "Ended(Some(0), 6 bytes) TooMuch(6 bytes)");
    }
}
