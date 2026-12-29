//! The external editor's turn at the terminal, as the shell sees it: while the editor
//! has the terminal (`release`, then `resume`, as for Ctrl-Z), the app does not read
//! the keyboard, and the Matrix worker, a task of its own, keeps syncing. What it says
//! meanwhile waits in [`HeldEvents`] (see [`hold_events_while`]) and is handed to the
//! app when the editor is done ([`next_matrix_event`]). The app's side, the request and
//! its outcome, is `App::take_editor_request` and `App::finish_editor`.
//!
//! Asked to end meanwhile (`SIGTERM`, `SIGHUP`: a logout, the terminal window closed),
//! the app passes the signal on to the editor and ends after it ([`end_on_signal`]).

use std::time::Duration;

use crate::app::App;
use crate::editor::{Editor, Kept, Outcome, Sent};
use crate::matrix::MatrixEvent;
use crate::rt;
pub use crate::shell::held_events::HeldEvents;

/// How long an editor told to end is given to save and end, before it is killed.
pub const EDITOR_GRACE: Duration = Duration::from_secs(3);
/// How often a signal is tried again on an editor that is not running yet.
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// Waits for `task` (the editor's round trip, on a thread of its own). If `asked` ends
/// first (with the number of a signal the app got), the signal is passed on to the
/// editor, which ends as it would on its own (saving what it can); one still running
/// `grace` later is killed. The round trip then ends as for any editor that ended, its
/// file removed. The second value says whether the app was asked to end. `SIGINT` is
/// not one of these: `Ctrl-C` in the terminal reaches the editor by itself.
pub async fn end_on_signal<T>(
    task: impl Future<Output = T>,
    editor: &Editor,
    asked: impl Future<Output = libc::c_int>,
    grace: Duration,
) -> (T, bool) {
    tokio::pin!(task, asked);
    let signal = tokio::select! {
        biased;
        done = &mut task => return (done, false),
        signal = &mut asked => signal,
    };
    let pass_on = async {
        loop {
            match editor.signal(signal) {
                Sent::Yes => break,
                // It may be starting just now.
                Sent::NotYet => rt::sleep(LOOK_AGAIN).await,
                // It has ended (the round trip ends too, a moment later), or cannot
                // be told: then it is waited for as it is.
                Sent::Never => std::future::pending::<()>().await,
            }
        }
        // One stopped (suspended from within) wakes to save and end; for one that
        // runs, this is nothing.
        editor.signal(libc::SIGCONT);
        rt::sleep(grace).await;
        editor.signal(libc::SIGKILL);
        std::future::pending::<()>().await;
    };
    tokio::pin!(pass_on);
    let done = tokio::select! {
        done = &mut task => done,
        () = &mut pass_on => task.await,
    };
    (done, true)
}

/// What follows the editor's turn. Its outcome goes to the app. Told to end meanwhile,
/// the app ends at once, without taking the terminal back with `take_back`: one that
/// hung up cannot be had back, and one that is still there is left as the editor left
/// it (it would be put back the next moment). Otherwise the terminal is taken back;
/// the screen was cleared, so pictures are sent again when drawn, and the title from
/// before was put back for the editor, so ours is written again too. With the outcome
/// comes where a file too long to take was kept, which the user is told (and nothing
/// else is: it is never logged). True if the app ends.
pub fn back_from_editor<E>(
    app: &mut App,
    (outcome, kept): (Outcome, Option<&Kept>),
    asked_to_end: bool,
    take_back: impl FnOnce() -> Result<(), E>,
) -> Result<bool, E> {
    if asked_to_end {
        // What the editor gave back is the draft now, kept as the app ends.
        app.finish_editor(outcome);
        app.quit();
        return Ok(true);
    }
    let taken_back = take_back();
    app.images.forget_encoded();
    app.terminal_is_back();
    app.finish_editor(outcome);
    if let Some(kept) = kept {
        app.show_toast(kept_message(kept));
    }
    taken_back.map(|()| false)
}

/// What the user is told of a file too long to take, and where it was kept.
fn kept_message(kept: &Kept) -> String {
    let said = "What the editor left is longer than 1 MiB; your draft is as it was.";
    match kept {
        Kept::Moved(file) => format!("{said} It is kept in {}", file.display()),
        Kept::LeftAt(folder) => format!(
            "{said} It is still in {}; copy it, as that folder may be cleared",
            folder.display()
        ),
    }
}

/// Waits for `editor` (the external editor, on a thread of its own) and meanwhile takes
/// what the worker says on `events` into `held`, where each snapshot is kept once. What
/// is waiting in the channel when the editor is done goes there too, behind the rest.
/// Nothing is handed to the app here. `events` is `None` in the demo.
pub async fn hold_events_while<T>(
    editor: impl Future<Output = T>,
    events: Option<&mut crate::matrix::MatrixEventRx>,
    held: &mut HeldEvents,
) -> T {
    let Some(events) = events else {
        return editor.await;
    };
    tokio::pin!(editor);
    let mut open = true;
    let outcome = loop {
        tokio::select! {
            biased;
            outcome = &mut editor => break outcome,
            event = events.recv(), if open => match event {
                Some(event) => held.push(event),
                // The worker is gone (the app is ending): nothing more will come.
                None => open = false,
            },
        }
    };
    while let Ok(event) = events.try_recv() {
        held.push(event);
    }
    outcome
}

/// The worker's next event for the app: what was held while the editor ran comes
/// first, in its order, then the channel. Never ends for the demo, which has no worker.
pub async fn next_matrix_event(
    held: &mut HeldEvents,
    events: Option<&mut crate::matrix::MatrixEventRx>,
) -> Option<MatrixEvent> {
    if let Some(event) = held.pop() {
        return Some(event);
    }
    match events {
        Some(events) => events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::{Failure, Request};
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::model::{ItemRef, Message};

    /// A fresh empty folder for one test, removed at its end.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "matrix-rat-test-{name}-{}",
                crate::paths::private_files::random_hex()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Runs the "editor" `sh -c script` (the file is `$1`; it writes its number into
    /// `$dir/pid` once it has set itself up, and then stops itself if `stopped`) on a
    /// draft, as the terminal does, and sends the app `signal` once it runs (or is
    /// stopped). Returns the outcome, whether the app was asked to end, how long it took
    /// after the signal, and the editor's number.
    async fn edit_and_signal(
        dir: &Scratch,
        script: &str,
        stopped: bool,
        signal: libc::c_int,
        grace: Duration,
    ) -> (Outcome, bool, Duration, libc::pid_t) {
        let pid = dir.0.join("pid");
        let stop = if stopped { "kill -STOP $$" } else { "" };
        // It runs for as long as this test program is there, should that be killed meanwhile.
        let script = format!(
            "{script}\necho $$ > '{}'\n{stop}\nwhile kill -0 $PPID 2> /dev/null; do sleep 0.05; done",
            pid.display()
        );
        let request = Request {
            argv: ["sh", "-c", &script, "sh"].map(str::to_owned).to_vec(),
            text: "draft".to_owned(),
        };
        let editor = Editor::default();
        let runner = editor.clone();
        let files = dir.0.join("files");
        let task = tokio::task::spawn_blocking(move || {
            crate::editor::edit(&request, &files, |argv, file| runner.run(argv, file))
        });
        let number = std::sync::OnceLock::new();
        let asked = async {
            loop {
                if let Ok(text) = std::fs::read_to_string(&pid)
                    && let Ok(pid) = text.trim().parse::<libc::pid_t>()
                {
                    if stopped {
                        assert!(
                            crate::child::testing::becomes(pid, |state| state == Some('T')).await
                        );
                    }
                    let _ = number.set((pid, crate::time::Instant::now()));
                    return signal;
                }
                rt::sleep(Duration::from_millis(10)).await;
            }
        };
        let (outcome, asked_to_end) = rt::timeout(
            Duration::from_secs(20),
            end_on_signal(task, &editor, asked, grace),
        )
        .await
        .expect("the editor ended");
        let (pid, signalled) = *number.get().expect("it started");
        // Nothing of the edit is left behind.
        assert_eq!(std::fs::read_dir(dir.0.join("files")).unwrap().count(), 0);
        (outcome.unwrap(), asked_to_end, signalled.elapsed(), pid)
    }

    /// A6-10: a `SIGTERM` to the app while the editor is open goes on to the editor,
    /// which saves and ends, and the app learns it is to end. Before, the editor's round
    /// trip ignored it: the app went on waiting for an editor that was never told.
    #[tokio::test]
    async fn the_editor_is_told_when_the_app_is_told_to_end() {
        let dir = Scratch::new("editor-term");
        let script = "trap 'printf saved > \"$1\"; exit 0' TERM";
        let (outcome, asked_to_end, took, pid) =
            edit_and_signal(&dir, script, false, libc::SIGTERM, Duration::from_secs(20)).await;
        assert!(asked_to_end);
        assert_eq!(outcome, Outcome::Text("saved".to_owned()));
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(crate::child::testing::becomes(pid, |state| state.is_none()).await);
    }

    /// A6-10: an editor that does not end when told to is killed after the grace, so
    /// that the app does end. Its draft is as it was.
    #[tokio::test]
    async fn an_editor_that_does_not_end_when_told_is_killed() {
        let dir = Scratch::new("editor-hup");
        let grace = Duration::from_millis(500);
        let (outcome, asked_to_end, took, pid) =
            edit_and_signal(&dir, "trap '' TERM HUP", false, libc::SIGHUP, grace).await;
        assert!(asked_to_end);
        assert_eq!(outcome, Outcome::Failed(Failure::Exit));
        assert!(took >= grace && took < Duration::from_secs(10), "{took:?}");
        assert!(crate::child::testing::becomes(pid, |state| state.is_none()).await);
    }

    /// Review L3: an editor that was stopped (suspended from within) is woken when
    /// told to end, so that it saves and ends. Before, the signal waited in the
    /// stopped editor until it was killed after the grace, and what it would have
    /// saved was lost.
    #[tokio::test]
    async fn a_stopped_editor_told_to_end_wakes_and_saves() {
        let dir = Scratch::new("editor-stopped");
        let grace = Duration::from_secs(5);
        let script = "trap 'printf saved > \"$1\"; exit 0' TERM";
        let (outcome, asked_to_end, took, pid) =
            edit_and_signal(&dir, script, true, libc::SIGTERM, grace).await;
        assert!(asked_to_end);
        assert_eq!(outcome, Outcome::Text("saved".to_owned()));
        assert!(took < grace, "{took:?}");
        assert!(crate::child::testing::becomes(pid, |state| state.is_none()).await);
    }

    /// Review L3: an editor that ended (or never started) is not looked for again and
    /// again: it says so, and the round trip is waited for as it is.
    #[test]
    fn an_editor_says_whether_it_can_still_be_told() {
        let editor = Editor::default();
        assert_eq!(editor.signal(0), Sent::NotYet);
        let dir = Scratch::new("editor-states");
        let file = dir.0.join("file");
        std::fs::write(&file, "").unwrap();
        assert!(
            editor
                .run(&["matrix-rat-no-such-editor".to_owned()], &file)
                .is_err()
        );
        assert_eq!(editor.signal(0), Sent::Never);
        let ended = Editor::default();
        assert!(ended.run(&["true".to_owned()], &file).unwrap());
        assert_eq!(ended.signal(0), Sent::Never);
    }

    /// Review M2: told to end while the editor was open, the app takes what the editor
    /// gave back and ends, without taking the terminal back (which wrote the TUI's
    /// set-up to a terminal that may have hung up, and cleared one that had not).
    /// Otherwise the terminal is taken back first, and a failure to do so is said.
    #[test]
    fn told_to_end_the_app_ends_without_taking_the_terminal_back() {
        let mut app = App::demo();
        let mut taken_back = false;
        let ends = back_from_editor::<()>(
            &mut app,
            (Outcome::Text("kept".to_owned()), None),
            true,
            || {
                taken_back = true;
                Ok(())
            },
        );
        assert_eq!(ends, Ok(true));
        assert!(!taken_back);
        assert!(app.should_quit());
        assert_eq!(app.composer.text(), "kept");

        let mut app = App::demo();
        let ends = back_from_editor(
            &mut app,
            (Outcome::Text("on".to_owned()), None),
            false,
            || {
                taken_back = true;
                Ok::<(), ()>(())
            },
        );
        assert_eq!(ends, Ok(false));
        assert!(taken_back);
        assert!(!app.should_quit());
        assert_eq!(app.composer.text(), "on");
        // An Enter that saved the file and ended the editor may still be down.
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        app.on_event(InputEvent::Key(enter));
        assert_eq!(app.composer.text(), "on");
        let failed = back_from_editor(&mut app, (Outcome::Unchanged, None), false, || Err("gone"));
        assert_eq!(failed, Err("gone"));
    }

    /// Review M4: a file too long to take leaves the draft as it was, and the user is
    /// told why and where it is kept; and if it could not be moved to the profile,
    /// that too.
    #[test]
    fn the_user_is_told_where_a_file_too_long_is_kept() {
        let mut app = App::demo();
        app.composer.insert("draft");
        let draft = app.composer.text().to_owned();
        let kept = Kept::Moved("/home/u/.local/share/matrix-rat/p/kept-edits/edit-0f.md".into());
        let ends = back_from_editor(
            &mut app,
            (Outcome::Failed(Failure::TooLarge), Some(&kept)),
            false,
            || Ok::<(), ()>(()),
        );
        assert_eq!(ends, Ok(false));
        assert_eq!(app.composer.text(), draft);
        let (toast, _) = app.toast.clone().expect("a toast");
        assert!(toast.contains("longer than 1 MiB"), "{toast}");
        assert!(toast.contains("kept-edits/edit-0f.md"), "{toast}");
        let left = Kept::LeftAt("/run/user/1000/matrix-rat/p-compose/kept-0f".into());
        back_from_editor(
            &mut app,
            (Outcome::Failed(Failure::TooLarge), Some(&left)),
            false,
            || Ok::<(), ()>(()),
        )
        .unwrap();
        let (toast, _) = app.toast.clone().expect("a toast");
        assert!(toast.contains("may be cleared"), "{toast}");
        assert!(toast.contains("p-compose/kept-0f"), "{toast}");
    }

    /// Without a signal the round trip is the editor's alone.
    #[tokio::test]
    async fn an_editor_not_told_anything_ends_by_itself() {
        let editor = Editor::default();
        let (done, asked_to_end) =
            end_on_signal(async { 7 }, &editor, std::future::pending(), EDITOR_GRACE).await;
        assert_eq!((done, asked_to_end), (7, false));
    }

    fn message(n: usize, own: bool) -> Message {
        Message {
            id: n.to_string(),
            item: Some(ItemRef::Event(format!("$e{n}"))),
            sender: if own { "me" } else { "ann" }.to_owned(),
            body: format!("line {n}"),
            own,
            ..Message::default()
        }
    }

    /// The open timeline of `room` as the worker sends it: `count` messages.
    fn timeline(room: &str, generation: u64, count: usize) -> MatrixEvent {
        MatrixEvent::Timeline {
            room_id: room.to_owned(),
            generation,
            messages: (0..count).map(|n| message(n, false)).collect(),
            reached_start: false,
            detached: None,
        }
    }

    /// A room list of `count` rooms.
    fn rooms(count: usize) -> MatrixEvent {
        let summary = |n: usize| crate::matrix::RoomSummary {
            id: format!("!r{n}"),
            name: format!("Room {n}"),
            category: crate::matrix::RoomCategory::Room,
            notifications: 0,
            preview: None,
            server_notifications: 0,
            mention: false,
            mentions: 0,
            unread: false,
            marked_unread: false,
            avatar: None,
            alias: None,
            direct: false,
            muted: false,
            encrypted: true,
            call_participants: 0,
            lineage: Default::default(),
        };
        MatrixEvent::Rooms((0..count).map(summary).collect())
    }

    fn failed(n: usize) -> MatrixEvent {
        MatrixEvent::ActionFailed(format!("failure {n}"))
    }

    fn drain(held: &mut HeldEvents) -> Vec<String> {
        std::iter::from_fn(|| held.pop())
            .map(|event| event.describe())
            .collect()
    }

    /// A long edit in a busy room: the worker goes on sending the whole open timeline on
    /// every change. Of those (and of the room lists) one is held, the newest, in the
    /// place of the first; every other event is held as it came, in order.
    #[tokio::test]
    async fn while_the_editor_runs_each_snapshot_is_held_once_and_the_rest_in_order() {
        let (worker, mut events) = crate::matrix::matrix_event_channel();
        let (done, wait) = std::sync::mpsc::channel::<()>();
        // The editor: a thread that blocks until the worker below has said everything.
        let editor = tokio::task::spawn_blocking(move || {
            wait.recv().unwrap();
            "edited"
        });
        let feeder = tokio::spawn(async move {
            for n in 1..=60 {
                worker.send(timeline("!a", 7, n)).unwrap();
                worker.send(rooms(n)).unwrap();
                if n % 20 == 0 {
                    worker.send(failed(n)).unwrap();
                }
                tokio::task::yield_now().await;
            }
            // Right before the editor ends: still taken in, behind the rest.
            worker.send(failed(99)).unwrap();
            worker.send(timeline("!a", 7, 61)).unwrap();
            done.send(()).unwrap();
            worker
        });
        let mut held = HeldEvents::default();
        let outcome = hold_events_while(editor, Some(&mut events), &mut held).await;
        assert_eq!(outcome.unwrap(), "edited");
        let _worker = feeder.await.unwrap();
        assert_eq!(
            drain(&mut held),
            [
                "Timeline(!a, generation 7, 61 messages, start: false, detached: false)",
                "Rooms(60)",
                "ActionFailed(failure 20)",
                "ActionFailed(failure 40)",
                "ActionFailed(failure 60)",
                "ActionFailed(failure 99)",
            ]
        );
        // Nothing was left behind in the channel.
        assert!(events.try_recv().is_err());
    }

    /// Snapshots of different things are kept apart: another room, another opening of
    /// the same room (a generation of its own), who types, the spaces. And none takes
    /// the place of one from before a session began or ended.
    #[test]
    fn only_a_snapshot_of_the_same_thing_and_session_is_replaced() {
        let mut held = HeldEvents::default();
        held.push(timeline("!a", 1, 1));
        held.push(timeline("!b", 1, 1));
        held.push(timeline("!a", 2, 1));
        held.push(MatrixEvent::Typing {
            generation: 2,
            names: vec!["ann".to_owned()],
        });
        held.push(MatrixEvent::Spaces(vec![Default::default()]));
        held.push(rooms(1));
        held.push(timeline("!a", 2, 2));
        held.push(MatrixEvent::Typing {
            generation: 2,
            names: Vec::new(),
        });
        held.push(MatrixEvent::Spaces(vec![Default::default(); 2]));
        held.push(MatrixEvent::NeedLogin { reason: None });
        held.push(rooms(2));
        held.push(MatrixEvent::LoggedIn {
            user_id: "@ann:example.org".to_owned(),
        });
        held.push(rooms(3));
        held.push(timeline("!a", 2, 3));
        held.push(rooms(4));
        assert_eq!(
            drain(&mut held),
            [
                "Timeline(!a, generation 1, 1 messages, start: false, detached: false)",
                "Timeline(!b, generation 1, 1 messages, start: false, detached: false)",
                "Timeline(!a, generation 2, 2 messages, start: false, detached: false)",
                "Typing(generation 2, 0)",
                "Spaces(2)",
                "Rooms(1)",
                "NeedLogin(None)",
                "Rooms(2)",
                "LoggedIn(@ann:example.org)",
                "Rooms(4)",
                "Timeline(!a, generation 2, 3 messages, start: false, detached: false)",
            ]
        );
        // Taking events out keeps the session's start where it is.
        held.push(rooms(5));
        held.push(MatrixEvent::NeedLogin { reason: None });
        held.push(rooms(6));
        assert_eq!(held.pop().unwrap().describe(), "Rooms(5)");
        held.push(rooms(7));
        assert_eq!(drain(&mut held), ["NeedLogin(None)", "Rooms(7)"]);
    }

    /// A reset of the timeline (the SDK cleared the room) is held where it came, after
    /// what came before it, and the timeline after it does not take its place, nor the
    /// one before: so the app still forgets that the start was reached, and only then
    /// hears whether the latest timeline has it. A timeline after it may take the place
    /// of the one after it.
    #[test]
    fn a_reset_timeline_is_held_where_it_came_and_never_replaced() {
        let start = |mut event: MatrixEvent| {
            if let MatrixEvent::Timeline { reached_start, .. } = &mut event {
                *reached_start = true;
            }
            event
        };
        let reset = |room: &str, generation| MatrixEvent::TimelineReset {
            room_id: room.to_owned(),
            generation,
        };
        let mut held = HeldEvents::default();
        held.push(start(timeline("!a", 1, 100)));
        held.push(MatrixEvent::Paginated {
            generation: 1,
            reached_start: true,
        });
        held.push(reset("!a", 1));
        held.push(timeline("!a", 1, 5));
        held.push(timeline("!a", 1, 6));
        held.push(reset("!a", 1));
        held.push(reset("!a", 1));
        held.push(timeline("!a", 1, 0));
        // Another room's timeline is no timeline of this reset.
        held.push(timeline("!b", 2, 3));
        held.push(timeline("!b", 2, 4));
        assert_eq!(
            drain(&mut held),
            [
                "Paginated(generation 1, start: true)",
                "TimelineReset(!a, generation 1)",
                "Timeline(!a, generation 1, 0 messages, start: false, detached: false)",
                "Timeline(!b, generation 2, 4 messages, start: false, detached: false)",
            ]
        );
    }

    /// A jump switches the worker to another room (`!b`, gen 2), then a late cancel
    /// restores the open room (`!a`, gen 1) with a reset and fresh timeline while the
    /// external editor holds events: `!b`'s snapshot does not disturb `!a`, and `!a`'s
    /// restored timeline stays behind its reset.
    #[test]
    fn a_late_cancel_restore_held_during_external_editor_replays_in_order() {
        let mut held = HeldEvents::default();
        held.push(timeline("!a", 1, 20));
        held.push(timeline("!b", 2, 5));
        held.push(MatrixEvent::TimelineReset {
            room_id: "!a".to_owned(),
            generation: 1,
        });
        held.push(timeline("!a", 1, 21));
        held.push(timeline("!a", 1, 22));
        assert_eq!(
            drain(&mut held),
            [
                "Timeline(!b, generation 2, 5 messages, start: false, detached: false)",
                "TimelineReset(!a, generation 1)",
                "Timeline(!a, generation 1, 22 messages, start: false, detached: false)",
            ]
        );
    }

    /// Back from the editor, the app gets what was held first, in order, then what the
    /// channel has.
    #[tokio::test]
    async fn what_was_held_comes_before_the_channel() {
        let (worker, mut events) = crate::matrix::matrix_event_channel();
        let mut held = HeldEvents::default();
        held.push(failed(1));
        held.push(failed(2));
        worker.send(failed(3)).unwrap();
        let mut seen = Vec::new();
        for _ in 0..3 {
            let event = next_matrix_event(&mut held, Some(&mut events)).await;
            seen.push(event.unwrap().describe());
        }
        assert_eq!(
            seen,
            [
                "ActionFailed(failure 1)",
                "ActionFailed(failure 2)",
                "ActionFailed(failure 3)"
            ]
        );
        // Without a worker (the demo) the editor is only waited for.
        let mut held = HeldEvents::default();
        assert_eq!(hold_events_while(async { 5 }, None, &mut held).await, 5);
        assert!(held.pop().is_none());
    }
}
