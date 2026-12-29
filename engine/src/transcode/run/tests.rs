//! What a job does with a stand-in for ffmpeg, and with the real one on a machine that has it.

use std::future::{Ready, pending, ready};
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tokio::sync::oneshot;

use super::*;
use crate::child::testing::{WAIT, alive, becomes, ended, notes_its_number, number, reaped};
use crate::child::{self, Program};
use crate::movie::Hdr;
use crate::movie::tests::iphone_mov;
use crate::upload::tests::Scratch;

/// A request to look at `input`, with no limit to speak of, and what stops it.
fn asked(id: u64, input: PathBuf, name: &str) -> (Request, oneshot::Sender<()>) {
    let (stop, stopped) = oneshot::channel();
    let request = Request {
        id,
        input,
        name: name.to_owned(),
        limit: u64::MAX,
        stop: stopped,
    };
    (request, stop)
}

/// Every event until the last word, which comes last.
async fn events(news: &mut UnboundedReceiver<Update>, id: u64) -> Vec<Event> {
    let mut seen = Vec::new();
    loop {
        let update = tokio::time::timeout(WAIT, news.recv())
            .await
            .expect("an answer in time")
            .expect("the job answers");
        assert_eq!(update.id, id);
        let last = matches!(
            update.event,
            Event::Unchanged | Event::Done(_) | Event::Failed | Event::TooLarge | Event::Stopped
        );
        seen.push(update.event);
        if last {
            return seen;
        }
    }
}

/// The private folders of converted videos left in `dir`.
fn folders(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().starts_with(FOLDER))
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default()
}

/// Stands in for looking for ffmpeg, and finds this.
fn finds(
    found: Result<Converter, Found>,
) -> impl FnOnce() -> Ready<Result<Converter, Found>> + Send {
    move || ready(found)
}

/// Stands in for looking for ffmpeg where nobody should.
fn not_looked_for() -> Ready<Result<Converter, Found>> {
    panic!("ffmpeg is not looked for")
}

/// A stand-in for ffmpeg called `name`: a shell script that notes its process number
/// in `dir` (in `{name}.pid`), then does `body` (`$out` is the file it is to write).
fn fake(dir: &Scratch, name: &str, body: &str) -> Converter {
    let noted = notes_its_number(&dir.0.join(format!("{name}.pid")));
    let script = format!("for last; do :; done\nout=${{last#file:}}\n{noted}\n{body}\n");
    let script = dir.file(&format!("{name}.sh"), script.as_bytes());
    Converter::for_test(script, false)
}

#[tokio::test]
async fn the_video_file_is_private_and_goes_with_its_folder() {
    let scratch = Scratch::new("transcode-file");
    let dir = scratch.0.join("run");
    let video = TempVideo::create(&dir, "IMG_0042.mp4").unwrap();
    assert_eq!(video.path().file_name().unwrap(), "IMG_0042.mp4");
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(video.path()), 0o600);
    assert_eq!(mode(video.path().parent().unwrap()), 0o700);
    assert_eq!(mode(&dir), 0o700);
    let other = TempVideo::create(&dir, "IMG_0042.mp4").unwrap();
    assert_ne!(other.path(), video.path());
    assert_eq!(folders(&dir).len(), 2);
    drop(video);
    drop(other);
    assert!(folders(&dir).is_empty());
    // Only a plain name.
    for bad in ["", ".", "..", "a/b.mp4", "/etc/x.mp4"] {
        assert!(TempVideo::create(&dir, bad).is_err(), "{bad}");
    }
    assert!(folders(&dir).is_empty());
}

#[test]
fn leftovers_of_our_own_are_removed_and_nothing_else() {
    let scratch = Scratch::new("transcode-leftovers");
    let dir = scratch.0.join("run");
    let left = TempVideo::create(&dir, "IMG_0042.mp4").unwrap();
    let path = left.path().to_owned();
    // As if the app had been killed: nothing removed it.
    std::mem::forget(left);
    let other = scratch.file("run/video-notes.txt", b"a file, not a folder");
    let theirs = scratch.file("run/mine/video-1/keep.mp4", b"not ours");
    let elsewhere = scratch.file("elsewhere/keep.mp4", b"kept");
    std::os::unix::fs::symlink(elsewhere.parent().unwrap(), dir.join("video-link")).unwrap();
    remove_leftovers(&dir);
    assert!(!path.exists() && !path.parent().unwrap().exists());
    assert!(fs::symlink_metadata(dir.join("video-link")).is_ok());
    assert!(other.exists() && theirs.exists() && elsewhere.exists());
    remove_leftovers(&scratch.0.join("missing"));
}

#[tokio::test]
async fn a_video_that_is_no_hevc_or_with_no_ffmpeg_goes_as_it_is() {
    let scratch = Scratch::new("transcode-unchanged");
    let dir = scratch.0.join("run");
    let h264 = scratch.file("clip.mov", &iphone_mov(b"avc1", true));
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let text = scratch.file("notes.mov", b"not a movie");
    // A pipe where the video was: not waited on (nobody writes to it).
    let pipe = scratch.0.join("pipe.mov");
    let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a plain system call on a string that ends in a zero.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    // Turns of its own: the tests run at once.
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let (news, mut answers) = unbounded_channel();
    let inputs = [
        (1, h264),
        (2, text),
        (3, scratch.0.join("gone.mov")),
        (6, pipe),
    ];
    for (id, input) in inputs {
        let (request, _stop) = asked(id, input, "x.mp4");
        run_with(request, dir.clone(), news.clone(), &OWN, not_looked_for).await;
        assert!(matches!(
            events(&mut answers, id).await[..],
            [Event::Unchanged]
        ));
    }
    for (id, found) in [(4, Found::NoFfmpeg), (5, Found::NoH264)] {
        let (request, _stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
        run_with(request, dir.clone(), news.clone(), &OWN, finds(Err(found))).await;
        let seen = events(&mut answers, id).await;
        assert!(
            matches!(seen[..], [Event::Found(told), Event::Unchanged] if told == found),
            "{seen:?}"
        );
    }
    assert!(folders(&dir).is_empty());
}

#[tokio::test]
async fn the_progress_is_told_and_the_result_must_be_h264() {
    let scratch = Scratch::new("transcode-fake");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    // The movie is 7.5 s long: 3 s are 40 %.
    let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
    let progress = "echo out_time_us=N/A; echo progress=continue; \
                    echo out_time_us=3000000; echo progress=continue; \
                    echo out_time_us=3000000; echo progress=continue; \
                    echo out_time_ms=7500000; echo progress=end";
    let body = format!("{progress}\ncat '{}' > \"$out\"", made.display());
    let converter = fake(&scratch, "ffmpeg", &body);
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let (news, mut answers) = unbounded_channel();
    let (request, _stop) = asked(1, hevc.clone(), "IMG_0042.mp4");
    run_with(
        request,
        dir.clone(),
        news.clone(),
        &OWN,
        finds(Ok(converter)),
    )
    .await;
    let seen = events(&mut answers, 1).await;
    let [
        Event::Found(Found::Ready { tone_map: false }),
        Event::Progress(Some(0)),
        Event::Progress(Some(40)),
        Event::Progress(Some(100)),
        Event::Done(converted),
    ] = &seen[..]
    else {
        panic!("{seen:?}");
    };
    assert_eq!(converted.size, fs::metadata(&made).unwrap().len());
    assert_eq!(converted.file.path().file_name().unwrap(), "IMG_0042.mp4");
    assert_eq!(
        fs::read(converted.file.path()).unwrap(),
        fs::read(&made).unwrap()
    );
    drop(seen);
    assert!(folders(&dir).is_empty());

    // Ended well, but what it wrote is no H.264 movie; or it failed: nothing is left.
    for (id, body) in [
        (2, "echo progress=end".to_owned()),
        (3, format!("cat '{}' > \"$out\"", hevc.display())),
        (4, format!("cat '{}' > \"$out\"; exit 1", made.display())),
    ] {
        let converter = fake(&scratch, "ffmpeg", &body);
        let (request, _stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
        run_with(
            request,
            dir.clone(),
            news.clone(),
            &OWN,
            finds(Ok(converter)),
        )
        .await;
        let seen = events(&mut answers, id).await;
        assert!(matches!(seen.last(), Some(Event::Failed)), "{id}: {seen:?}");
        assert!(folders(&dir).is_empty());
    }
    // ffmpeg could not be started.
    let missing = Converter::new(scratch.0.join("no-such-ffmpeg"), true);
    let (request, _stop) = asked(5, hevc.clone(), "IMG_0042.mp4");
    run_with(request, dir.clone(), news.clone(), &OWN, finds(Ok(missing))).await;
    let seen = events(&mut answers, 5).await;
    assert!(matches!(seen.last(), Some(Event::Failed)), "{seen:?}");
    assert!(folders(&dir).is_empty());
    // None of them kept the turn.
    assert_eq!(OWN.turn.available_permits(), 1);

    // Done, but larger than the limit (ffmpeg said nothing of its size): too large,
    // and nothing is left. As large as the limit is fine.
    let size = fs::metadata(&made).unwrap().len();
    for (id, limit, done) in [(6, size - 1, false), (7, size, true)] {
        let body = format!("echo progress=end\ncat '{}' > \"$out\"", made.display());
        let converter = fake(&scratch, "ffmpeg", &body);
        let (mut request, _stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
        request.limit = limit;
        run_with(
            request,
            dir.clone(),
            news.clone(),
            &OWN,
            finds(Ok(converter)),
        )
        .await;
        let seen = events(&mut answers, id).await;
        match seen.last() {
            Some(Event::Done(converted)) if done => assert_eq!(converted.size, size),
            Some(Event::TooLarge) if !done => {}
            _ => panic!("{id}: {seen:?}"),
        }
        drop(seen);
        assert!(folders(&dir).is_empty());
    }
}

#[tokio::test]
async fn ffmpeg_writing_more_than_can_be_sent_is_stopped_at_once() {
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let scratch = Scratch::new("transcode-too-large");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let child = scratch.0.join("child");
    // It says how much it wrote: within the limit; starts something; then past it.
    let body = format!(
        "echo total_size=1000; echo out_time_us=3000000; echo progress=continue\n\
         sleep 60 &\necho $! > '{at}.new' && mv '{at}.new' '{at}'\n\
         echo total_size=1001; echo out_time_us=4000000; echo progress=continue\n\
         wait",
        at = child.display()
    );
    let converter = fake(&scratch, "ffmpeg", &body);
    let (news, mut answers) = unbounded_channel();
    let (mut request, _stop) = asked(1, hevc, "IMG_0042.mp4");
    request.limit = 1000;
    let task = tokio::spawn(run_with(
        request,
        dir.clone(),
        news,
        &OWN,
        finds(Ok(converter)),
    ));
    let pid = number(&scratch.0.join("ffmpeg.pid")).await;
    let seen = events(&mut answers, 1).await;
    assert!(
        matches!(
            seen[..],
            [
                Event::Found(_),
                Event::Progress(Some(0)),
                Event::Progress(Some(40)),
                Event::TooLarge
            ]
        ),
        "{seen:?}"
    );
    task.await.unwrap();
    assert!(reaped(pid), "ffmpeg was killed and waited for");
    assert!(ended(number(&child).await).await);
    assert!(folders(&dir).is_empty());
    assert_eq!(OWN.turn.available_permits(), 1);
}

#[tokio::test]
async fn ffmpeg_that_gets_no_further_is_stopped() {
    // A short while to get no further in, for the test.
    static OWN: Jobs = Jobs::new(Duration::from_secs(1), &PROGRAMS);
    let scratch = Scratch::new("transcode-stall");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let (news, mut answers) = unbounded_channel();
    for (id, body) in [
        // Silent.
        (
            1,
            "echo out_time_us=1000000; echo progress=continue\nexec sleep 60",
        ),
        // Talking, but saying the same.
        (
            2,
            "while :; do echo out_time_us=1000000; echo total_size=10; \
             echo progress=continue; sleep 0.05; done",
        ),
        // Its output closed, but not ended.
        (3, "echo progress=continue\nexec >&-\nexec sleep 60"),
    ] {
        let name = format!("ffmpeg{id}");
        let converter = fake(&scratch, &name, body);
        let (request, _stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
        let task = tokio::spawn(run_with(
            request,
            dir.clone(),
            news.clone(),
            &OWN,
            finds(Ok(converter)),
        ));
        let pid = number(&scratch.0.join(format!("{name}.pid"))).await;
        let seen = events(&mut answers, id).await;
        assert!(matches!(seen.last(), Some(Event::Failed)), "{id}: {seen:?}");
        task.await.unwrap();
        assert!(reaped(pid), "{id}: ffmpeg was killed and waited for");
        assert!(folders(&dir).is_empty());
        assert_eq!(OWN.turn.available_permits(), 1);
    }
}

/// The time is the one since it got further last: this one takes longer in all.
#[tokio::test]
async fn ffmpeg_that_is_slow_but_always_gets_a_little_further_is_waited_for() {
    static OWN: Jobs = Jobs::new(Duration::from_secs(3), &PROGRAMS);
    let scratch = Scratch::new("transcode-slow");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
    let body = format!(
        "t=1; while [ $t -le 35 ]; do \
         echo out_time_us=${{t}}00000; echo progress=continue; t=$((t+1)); sleep 0.1; done\n\
         echo progress=end\ncat '{}' > \"$out\"",
        made.display()
    );
    let converter = fake(&scratch, "ffmpeg", &body);
    let (news, mut answers) = unbounded_channel();
    let (request, _stop) = asked(1, hevc, "IMG_0042.mp4");
    run_with(request, dir, news, &OWN, finds(Ok(converter))).await;
    let seen = events(&mut answers, 1).await;
    assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
}

/// Converts with an ffmpeg that does `body` until the file `$end` is there, stops the
/// app (Ctrl-Z) `meanwhile`, and lets ffmpeg come to its end once the app is back. It
/// may get no further for `stall`.
async fn stopped_with_the_app(
    name: &str,
    body: &str,
    stall: Duration,
    meanwhile: Duration,
) -> Vec<Event> {
    let holds: &'static Holds = Box::leak(Box::new(Holds::new()));
    let jobs: &'static Jobs = Box::leak(Box::new(Jobs::new(stall, holds)));
    let scratch = Scratch::new(name);
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
    let end = scratch.0.join("end");
    let busy = scratch.0.join("busy");
    let body = format!(
        "end='{}'\nbusy='{}'\n{body}\ncat '{}' > \"$out\"",
        end.display(),
        busy.display(),
        made.display()
    );
    let converter = fake(&scratch, "ffmpeg", &body);
    let (news, mut answers) = unbounded_channel();
    let (request, _stop) = asked(1, hevc, "IMG_0042.mp4");
    let dir = scratch.0.join("run");
    let task = tokio::spawn(run_with(request, dir, news, jobs, finds(Ok(converter))));
    let pid = number(&scratch.0.join("ffmpeg.pid")).await;
    while !busy.exists() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // For what it said (or that it says no more) to be read; were it not by then, the
    // test would only see less.
    tokio::time::sleep(Duration::from_millis(200)).await;
    holds.hold(true);
    assert!(becomes(pid, |state| state == Some('T')).await, "it stopped");
    fs::write(&end, b"").unwrap();
    tokio::time::sleep(meanwhile).await;
    while let Ok(update) = answers.try_recv() {
        assert!(
            matches!(update.event, Event::Found(_) | Event::Progress(_)),
            "{:?}",
            update.event
        );
    }
    holds.hold(false);
    let seen = events(&mut answers, 1).await;
    task.await.unwrap();
    assert!(reaped(pid));
    assert_eq!(jobs.turn.available_permits(), 1);
    seen
}

/// While the app is stopped, so is the ffmpeg converting, and that does not count as
/// getting no further, however long it is.
#[tokio::test]
async fn ffmpeg_stops_with_the_app_and_goes_on_when_it_is_back() {
    // Always a little further.
    let body = "t=1; while [ ! -e \"$end\" ]; do echo out_time_us=${t}00000; \
                echo progress=continue; t=$((t+1)); : > \"$busy\"; sleep 0.05; done\n\
                echo progress=end";
    let stall = Duration::from_secs(4);
    let seen = stopped_with_the_app("transcode-hold", body, stall, stall * 5 / 4).await;
    assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
}

/// Also one that has closed its output and works on.
#[tokio::test]
async fn ffmpeg_that_said_its_last_word_still_stops_with_the_app() {
    let body = "echo progress=end\nexec >&-\n: > \"$busy\"\n\
                while [ ! -e \"$end\" ]; do sleep 0.05; done";
    let seen = stopped_with_the_app("transcode-hold-late", body, STALL, Duration::ZERO).await;
    assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
}

#[tokio::test]
async fn one_video_is_looked_at_at_a_time() {
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let scratch = Scratch::new("transcode-looks");
    let dir = scratch.0.join("run");
    let h264 = scratch.file("clip.mov", &iphone_mov(b"avc1", true));
    let (news, mut answers) = unbounded_channel();
    // Another job looks.
    let looking = OWN.looks.acquire().await.unwrap();
    let (request, _stop) = asked(1, h264.clone(), "x.mp4");
    let first = tokio::spawn(run_with(
        request,
        dir.clone(),
        news.clone(),
        &OWN,
        not_looked_for,
    ));
    let (request, stop) = asked(2, h264, "x.mp4");
    let second = tokio::spawn(run_with(request, dir.clone(), news, &OWN, not_looked_for));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(answers.is_empty(), "both wait for their turn to look");
    // One stopped while it waits leaves the line; the other looks once it may.
    drop(stop);
    let update = tokio::time::timeout(WAIT, answers.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!((update.id, update.event), (2, Event::Stopped)));
    second.await.unwrap();
    assert!(answers.is_empty());
    drop(looking);
    assert!(matches!(
        events(&mut answers, 1).await[..],
        [Event::Unchanged]
    ));
    first.await.unwrap();
    assert_eq!(OWN.looks.available_permits(), 1);
}

/// The job stops at once and does not wait for the answer, and the next one may look.
#[tokio::test]
async fn a_job_told_to_stop_while_ffmpeg_is_asked_gives_its_turn_to_look_back() {
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let scratch = Scratch::new("transcode-stop-asking");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let pid_file = scratch.0.join("asked.pid");
    for told_to_stop in [true, false] {
        let _ = fs::remove_file(&pid_file);
        // Asked, it does not answer.
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!("{}\nexec sleep 600", notes_its_number(&pid_file)));
        let asks = || async move {
            let program = Program {
                command,
                input: None,
                output: Some(100),
            };
            child::run(program, PROGRAMS.limit(Duration::from_secs(600)), pending()).await;
            Err(Found::NoFfmpeg)
        };
        let (news, mut answers) = unbounded_channel();
        let (request, stop) = asked(1, hevc.clone(), "IMG_0042.mp4");
        let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, asks));
        let pid = number(&pid_file).await;
        assert_eq!(OWN.looks.available_permits(), 0);
        // Sent to, or dropped with the chip: the same.
        if told_to_stop {
            stop.send(()).unwrap();
        } else {
            drop(stop);
        }
        assert!(matches!(
            events(&mut answers, 1).await[..],
            [Event::Stopped]
        ));
        task.await.unwrap();
        assert_eq!(OWN.looks.available_permits(), 1);
        assert!(ended(pid).await, "what was asked is killed");
        assert!(folders(&dir).is_empty());
    }
}

#[tokio::test]
async fn a_job_told_to_stop_as_its_turn_comes_starts_no_ffmpeg() {
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let scratch = Scratch::new("transcode-stop-at-turn");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let converter = fake(&scratch, "ffmpeg", "echo progress=end");
    // Another job converts.
    let converting = OWN.turn.acquire().await.unwrap();
    let (news, mut answers) = unbounded_channel();
    let (request, stop) = asked(1, hevc, "IMG_0042.mp4");
    let task = tokio::spawn(run_with(
        request,
        dir.clone(),
        news,
        &OWN,
        finds(Ok(converter)),
    ));
    assert!(matches!(next(&mut answers).await, Event::Found(_)));
    assert!(matches!(next(&mut answers).await, Event::Waiting));
    // Its chip taken off as the turn comes.
    stop.send(()).unwrap();
    drop(converting);
    assert!(matches!(
        events(&mut answers, 1).await[..],
        [Event::Stopped]
    ));
    task.await.unwrap();
    assert!(!scratch.0.join("ffmpeg.pid").exists());
    assert!(folders(&dir).is_empty());
    assert_eq!(OWN.turn.available_permits(), 1);
}

#[tokio::test]
async fn stopping_kills_ffmpeg_and_what_it_started_and_removes_its_file() {
    let scratch = Scratch::new("transcode-stop");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let child = scratch.0.join("child");
    let pid_file = scratch.0.join("ffmpeg.pid");
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let body = format!(
        "echo out_time_us=1000000; echo progress=continue\nsleep 60 &\necho $! > '{}'\nwait",
        child.display()
    );
    for told_to_stop in [true, false] {
        let _ = fs::remove_file(&pid_file);
        let _ = fs::remove_file(&child);
        let converter = fake(&scratch, "ffmpeg", &body);
        let (news, mut answers) = unbounded_channel();
        let (request, stop) = asked(1, hevc.clone(), "IMG_0042.mp4");
        let job = run_with(request, dir.clone(), news, &OWN, finds(Ok(converter)));
        let task = tokio::spawn(job);
        let pid = number(&pid_file).await;
        let started = number(&child).await;
        assert!(alive(pid) && alive(started));
        assert_eq!(folders(&dir).len(), 1);
        // Sent to, or dropped with the chip: the same.
        if told_to_stop {
            stop.send(()).unwrap();
        } else {
            drop(stop);
        }
        let seen = events(&mut answers, 1).await;
        assert!(matches!(seen.last(), Some(Event::Stopped)), "{seen:?}");
        task.await.unwrap();
        assert!(reaped(pid), "ffmpeg was killed and waited for");
        assert!(ended(started).await, "what it started is gone too");
        assert!(folders(&dir).is_empty(), "its file is removed");
    }

    // The task dropped (the app ended): nothing is left either.
    let converter = fake(&scratch, "ffmpeg", "exec sleep 60");
    let (news, _answers) = unbounded_channel();
    let (request, _stop) = asked(2, hevc, "IMG_0042.mp4");
    let _ = fs::remove_file(&pid_file);
    let task = tokio::spawn(run_with(
        request,
        dir.clone(),
        news,
        &OWN,
        finds(Ok(converter)),
    ));
    let pid = number(&pid_file).await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(ended(pid).await, "ffmpeg is killed");
    assert!(folders(&dir).is_empty());
    // And its turn with it.
    assert_eq!(OWN.turn.available_permits(), 1);
}

/// The next event of a job, which is to come.
async fn next(news: &mut UnboundedReceiver<Update>) -> Event {
    let update = tokio::time::timeout(WAIT, news.recv())
        .await
        .expect("an answer in time")
        .expect("the job answers");
    update.event
}

#[tokio::test]
async fn one_video_is_converted_at_a_time_and_a_waiting_one_stops_cleanly() {
    static OWN: Jobs = Jobs::new(STALL, &PROGRAMS);
    let scratch = Scratch::new("transcode-turns");
    let dir = scratch.0.join("run");
    let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
    let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
    let pid = |id: u64| scratch.0.join(format!("ffmpeg{id}.pid"));
    // Each job its own ffmpeg, its own answers and its own stop.
    let job = |id, body: &str| {
        let name = format!("ffmpeg{id}");
        let converter = fake(&scratch, &name, body);
        let (news, answers) = unbounded_channel();
        let (request, stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
        let task = tokio::spawn(run_with(
            request,
            dir.clone(),
            news,
            &OWN,
            finds(Ok(converter)),
        ));
        (task, answers, stop)
    };

    // The first converts until it is stopped.
    let body = "echo out_time_us=1000000; echo progress=continue\nexec sleep 60";
    let (first, mut first_news, first_stop) = job(1, body);
    let first_pid = number(&pid(1)).await;
    assert!(matches!(next(&mut first_news).await, Event::Found(_)));
    assert!(matches!(next(&mut first_news).await, Event::Progress(_)));
    // The two after it look at their videos and wait in line, one after the other
    // (each says so once it is in line), their ffmpeg not started.
    let done = format!("echo progress=end\ncat '{}' > \"$out\"", made.display());
    let (second, mut second_news, second_stop) = job(2, &done);
    assert!(matches!(next(&mut second_news).await, Event::Found(_)));
    assert!(matches!(next(&mut second_news).await, Event::Waiting));
    let (third, mut third_news, _third_stop) = job(3, &done);
    assert!(matches!(next(&mut third_news).await, Event::Found(_)));
    assert!(matches!(next(&mut third_news).await, Event::Waiting));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!pid(2).exists() && !pid(3).exists());
    assert_eq!(folders(&dir).len(), 3);

    // The second's chip taken off while it waits, first in line: it stops, and
    // nothing of it is left.
    drop(second_stop);
    assert!(matches!(
        events(&mut second_news, 2).await[..],
        [Event::Stopped]
    ));
    second.await.unwrap();
    assert!(!pid(2).exists());
    assert_eq!(folders(&dir).len(), 2);
    assert!(alive(first_pid) && !pid(3).exists());

    // The first stopped: the third gets the turn the second gave up, once the
    // first's ffmpeg has ended.
    first_stop.send(()).unwrap();
    let seen = events(&mut first_news, 1).await;
    assert!(matches!(seen.last(), Some(Event::Stopped)), "{seen:?}");
    first.await.unwrap();
    let third_pid = number(&pid(3)).await;
    assert!(reaped(first_pid));
    assert_ne!(third_pid, first_pid);
    let seen = events(&mut third_news, 3).await;
    assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
    assert!(!seen.iter().any(|event| matches!(event, Event::Waiting)));
    third.await.unwrap();
    assert!(!pid(2).exists());
    drop(seen);
    assert!(folders(&dir).is_empty());
    assert_eq!(OWN.turn.available_permits(), 1);
}

/// Whether this machine's ffmpeg can make HEVC and H.264; says why not.
fn real_ffmpeg() -> bool {
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output();
    let Ok(encoders) = encoders else {
        eprintln!("skipped: no ffmpeg here");
        return false;
    };
    let listing = String::from_utf8_lossy(&encoders.stdout);
    for encoder in ["libx265", "libx264"] {
        if !crate::transcode::lists(&listing, encoder) {
            eprintln!("skipped: ffmpeg here has no {encoder}");
            return false;
        }
    }
    true
}

/// Where the test videos were recorded, as an iPhone says it.
const PLACE: &str = "+52.5200+013.4050/";

/// Makes a 2 s HEVC .mov at `path` with ffmpeg, as a phone makes one: QuickTime,
/// `hvc1`, AAC, and the place it was recorded at in Apple's own key; `video` are the
/// options of its video.
fn make_hevc(path: &Path, video: &[&str]) -> bool {
    Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-nostdin", "-noautorotate"])
        .args(["-display_rotation", "90", "-f", "lavfi"])
        .args(["-i", "testsrc=size=320x240:rate=30:duration=2"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args(["-c:v", "libx265", "-x265-params", "log-level=error"])
        .args(video)
        .args(["-tag:v", "hvc1", "-c:a", "aac", "-shortest"])
        .arg("-metadata")
        .arg(format!("com.apple.quicktime.location.ISO6709={PLACE}"))
        .args(["-movflags", "use_metadata_tags", "-f", "mov"])
        .arg(path)
        .status()
        .is_ok_and(|status| status.success())
}

/// Copies the HEVC .mov at `from` to `to` with only the file saying its frames are
/// HLG in BT.2020 (its `colr` box), not the frames themselves.
fn said_hlg_by_the_file(from: &Path, to: &Path) -> bool {
    Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-nostdin", "-i"])
        .arg(from)
        .args(["-map", "0", "-c", "copy", "-color_trc", "arib-std-b67"])
        .args(["-color_primaries", "bt2020", "-colorspace", "bt2020nc"])
        .args(["-f", "mov"])
        .arg(to)
        .status()
        .is_ok_and(|status| status.success())
}

/// What ffprobe says the file at `path` says of itself, one `TAG:key=value` a line.
fn tags(path: &Path) -> String {
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "format_tags"])
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&probe.stdout).into_owned()
}

/// What ffprobe says of the video of the file at `path`, one `key=value` a line.
fn probe(path: &Path) -> String {
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_streams"])
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(path)
        .output()
        .unwrap();
    String::from_utf8_lossy(&probe.stdout).into_owned()
}

/// Converts the video at `input` with the real job; every event, the last one
/// `Done`.
async fn convert(input: &Path, dir: &Path) -> Vec<Event> {
    let (news, mut answers) = unbounded_channel();
    let (request, _stop) = asked(1, input.to_owned(), "IMG_0042.mp4");
    run(request, dir.to_owned(), news).await;
    let seen = events(&mut answers, 1).await;
    assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
    assert!(
        matches!(seen[0], Event::Found(Found::Ready { .. })),
        "{seen:?}"
    );
    // The share done only grows, and ends at 100.
    let shares: Vec<u8> = seen
        .iter()
        .filter_map(|event| match event {
            Event::Progress(share) => *share,
            _ => None,
        })
        .collect();
    assert!(
        shares.is_sorted() && shares.last() == Some(&100),
        "{shares:?}"
    );
    seen
}

/// The converted video of the events of a conversion.
fn converted(seen: &[Event]) -> &Converted {
    match seen.last() {
        Some(Event::Done(converted)) => converted,
        _ => panic!("{seen:?}"),
    }
}

/// A real HEVC .mov from ffmpeg, made as a phone makes one (QuickTime, `hvc1`, AAC,
/// frames turned a quarter by the matrix, the place it was recorded at), converted
/// by the real job with the real ffmpeg: H.264 comes out, its frames upright (no
/// turn left to do), as long as before, played whole, and still saying where it was
/// recorded; one at 120 frames a second comes out at 60. An HDR one (HLG, as an
/// iPhone's) comes out SDR where ffmpeg can tone-map, also when only the file says
/// it is HDR. Runs where ffmpeg has libx265 and libx264 (the build machine's gate);
/// elsewhere it says so and checks nothing.
#[tokio::test]
async fn a_real_hevc_video_becomes_an_upright_h264_mp4() {
    if !real_ffmpeg() {
        return;
    }
    let scratch = Scratch::new("transcode-real");
    let dir = scratch.0.join("run");
    let mov = scratch.0.join("IMG_0042.MOV");
    assert!(make_hevc(&mov, &[]));
    let before = Movie::read_from(&mut fs::File::open(&mov).unwrap()).unwrap();
    assert!(before.hevc() && before.hdr.is_none());
    assert!(tags(&mov).contains(PLACE));
    let seen = convert(&mov, &dir).await;
    let path = converted(&seen).file.path();
    let movie = Movie::read_from(&mut fs::File::open(path).unwrap()).unwrap();
    assert_eq!(movie.codec, Some(*b"avc1"));
    assert_eq!(movie.audio, Some(*b"mp4a"));
    assert!(!movie.quicktime && !movie.hevc() && movie.hdr.is_none());
    let length = movie.duration.unwrap();
    assert!(
        length >= Duration::from_millis(1900) && length <= Duration::from_millis(2200),
        "{length:?}"
    );
    // Upright: the frames are as tall as they are shown, and nothing says to turn
    // them.
    assert_eq!((movie.width, movie.height), (240, 320));
    let said = probe(path);
    assert!(said.contains("codec_name=h264"), "{said}");
    assert!(
        said.contains("\nwidth=240\n") && said.contains("\nheight=320\n"),
        "{said}"
    );
    assert!(said.contains("pix_fmt=yuv420p\n"), "{said}");
    assert!(
        !said.contains("rotation") && !said.contains("Display Matrix"),
        "{said}"
    );
    // 30 frames a second, as it was.
    assert!(said.contains("\nr_frame_rate=30/1\n"), "{said}");
    let decoded = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-xerror", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(decoded.status.success() && decoded.stderr.is_empty());
    // The place it was recorded at is kept, and the file says what it is itself
    // (not the original's brands).
    let said = tags(path);
    let place = format!("TAG:com.apple.quicktime.location.ISO6709={PLACE}\n");
    assert!(said.contains(&place), "{said}");
    assert!(said.contains("TAG:major_brand=isom\n"), "{said}");
    assert!(!said.contains("qt  "), "{said}");
    drop(seen);
    assert!(folders(&dir).is_empty());

    // At 120 frames a second (as an iPhone 16 Pro records 4K): 60 come out, what a
    // phone decodes.
    let fast = scratch.0.join("IMG_0045.MOV");
    assert!(make_hevc(&fast, &["-r", "120"]));
    assert!(probe(&fast).contains("\nr_frame_rate=120/1\n"));
    let seen = convert(&fast, &dir).await;
    let said = probe(converted(&seen).file.path());
    assert!(said.contains("\nr_frame_rate=60/1\n"), "{said}");
    assert!(said.contains("\navg_frame_rate=60/1\n"), "{said}");
    drop(seen);
    assert!(folders(&dir).is_empty());

    // HDR: 10-bit HLG in BT.2020, said of the frames (ffmpeg's options for the
    // encoder alone give way to what the frames say).
    let hlg = scratch.0.join("IMG_0043.MOV");
    let hdr = "setparams=color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc,\
               format=yuv420p10le";
    if !make_hevc(&hlg, &["-vf", hdr]) {
        eprintln!("HDR part skipped: libx265 here makes no 10-bit HEVC");
        return;
    }
    // And one whose frames say nothing of it, only the file: as the file says.
    let plain = scratch.0.join("plain.mov");
    let file_only = scratch.0.join("IMG_0044.MOV");
    assert!(make_hevc(&plain, &["-pix_fmt", "yuv420p10le"]));
    assert!(said_hlg_by_the_file(&plain, &file_only));
    for input in [hlg, file_only] {
        let before = Movie::read_from(&mut fs::File::open(&input).unwrap()).unwrap();
        assert!(before.hevc() && before.hdr == Some(Hdr::Hlg));
        let seen = convert(&input, &dir).await;
        let Event::Found(Found::Ready { tone_map }) = seen[0] else {
            panic!("{seen:?}");
        };
        let said = probe(converted(&seen).file.path());
        assert!(
            said.contains("codec_name=h264") && said.contains("pix_fmt=yuv420p\n"),
            "{said}"
        );
        if tone_map {
            assert!(said.contains("color_transfer=bt709"), "{said}");
            assert!(said.contains("color_primaries=bt709"), "{said}");
        } else {
            eprintln!("tone mapping not checked: ffmpeg here has no zscale or tonemap");
        }
    }
    assert!(folders(&dir).is_empty());
}
