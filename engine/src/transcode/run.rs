//! Converting on this machine: ffmpeg found on `PATH` and asked once what it can do,
//! the private file the converted video is written to, and the job that looks at a
//! video and converts it.
//!
//! The job is a task of its own on the async threads. Reading the video's boxes and
//! asking ffmpeg are done on a blocking thread; ffmpeg itself is started from the task
//! (as the audio players are, `audio::child`): in a process group of its own, killed
//! with all it started when the app says stop or the task is dropped, and by the kernel
//! when the app dies any other way. What ffmpeg says of errors goes nowhere: it could
//! name the file.
//!
//! The jobs take their turns ([`JOBS`]): one looks at its video at a time, and one
//! converts at a time; the others wait in line, in the order they asked. ffmpeg is
//! stopped once it has written more than can be sent, or got no further for a long
//! while. While the app is stopped (Ctrl-Z, [`hold`]) so is the ffmpeg converting, which
//! the terminal's stop does not reach, and that while does not count.

use std::fs::{self, DirBuilder, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot::error::TryRecvError;

use super::{
    Converted, Converter, Event, Found, Plan, Progress, Request, TempVideo, Update, arguments,
    lists,
};
use crate::audio::Group;
use crate::clipboard::Ran;
use crate::movie::Movie;
use crate::rt;
use crate::time::Instant;

/// How long ffmpeg may take to list its encoders or its filters.
const ASK_LIMIT: Duration = Duration::from_secs(10);
/// The most such a list may be; ffmpeg's are some tens of kilobytes.
const LIST_MAX: u64 = 1 << 20;
/// The most of one progress line that is kept; ffmpeg's are a few dozen bytes.
const LINE_MAX: usize = 1024;
/// How the private folders of converted videos start.
const FOLDER: &str = "video-";
/// How long ffmpeg may get no further (neither in the movie nor in bytes written)
/// before it is taken for stuck and stopped. It says how far it got twice a second, and
/// even a slow machine writes something in this time.
const STALL: Duration = Duration::from_secs(120);

/// What the ffmpeg at a path can do, asked once and kept: whether it has libx264, and
/// whether it has both `zscale` and `tonemap`.
struct Asked {
    program: PathBuf,
    h264: bool,
    tone_map: bool,
    /// It listed its filters: else it is asked again next time, as a list that did not
    /// come in time says nothing of what it has.
    filters_listed: bool,
}

/// The last ffmpeg asked. Another one (installed meanwhile, or a system update that
/// points the same name at a new one) is asked again.
static ASKED: Mutex<Option<Asked>> = Mutex::new(None);

/// What the jobs share. Their turns are fair: the jobs waiting for one get it in the
/// order they asked for it.
struct Jobs {
    /// The one turn to look at a video: a look may read a large `moov` box into memory
    /// (and twenty files may be dropped at once). So the jobs also come to the line for
    /// converting in the order they asked to look.
    looks: Semaphore,
    /// The one turn to convert, taken once the video is looked at and held until its
    /// ffmpeg has ended: ffmpeg takes every core it finds.
    turn: Semaphore,
    /// How long ffmpeg may get no further ([`STALL`]).
    stall: Duration,
    /// The app stopped (Ctrl-Z), and the ffmpeg converting.
    held: Mutex<Hold>,
}

/// The app stopped (Ctrl-Z), and the ffmpeg converting: in a process group of its own,
/// the terminal's stop does not reach it, so it is stopped with the app and goes on
/// with it here.
struct Hold {
    /// The app is stopped.
    on: bool,
    /// When it was back last.
    back: Option<Instant>,
    /// The process group of the ffmpeg converting, while it is not waited for (until
    /// then its number is its own): [`Holding`] keeps it here.
    group: Option<libc::pid_t>,
}

impl Jobs {
    const fn new(stall: Duration) -> Self {
        Self {
            looks: Semaphore::const_new(1),
            turn: Semaphore::const_new(1),
            stall,
            held: Mutex::new(Hold {
                on: false,
                back: None,
                group: None,
            }),
        }
    }

    fn hold_state(&self) -> std::sync::MutexGuard<'_, Hold> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The app stops (`on`, Ctrl-Z) or is back: so does the ffmpeg converting.
    fn hold(&self, on: bool) {
        let mut hold = self.hold_state();
        if hold.on == on {
            return;
        }
        hold.on = on;
        if !on {
            hold.back = Some(Instant::now());
        }
        if let Some(group) = hold.group {
            let signal = if on { libc::SIGSTOP } else { libc::SIGCONT };
            // SAFETY: a plain system call. The group's leader is not waited for while
            // it is kept here (`Holding` borrows it), so its number is not another's;
            // and it is above zero (`Group::spawn`), never this app's own group or all
            // of the user's.
            unsafe { libc::kill(-group, signal) };
        }
    }

    /// ffmpeg got no further by `deadline`: the deadline it gets instead if the app
    /// was stopped meanwhile (the whole while again from its return; from now while
    /// it still is), `None` if it is stuck.
    fn excused(&self, deadline: Instant) -> Option<Instant> {
        let hold = self.hold_state();
        if hold.on {
            return Some(Instant::now() + self.stall);
        }
        let later = hold.back? + self.stall;
        (later > deadline).then_some(later)
    }

    /// Keeps `ffmpeg` here to be stopped with the app (at once, if it is stopped),
    /// until what this gives is dropped: before ffmpeg is waited for, which the borrow
    /// makes sure of.
    fn holding<'a>(&'a self, ffmpeg: &'a Group) -> Holding<'a> {
        let mut hold = self.hold_state();
        hold.group = Some(ffmpeg.id());
        if hold.on {
            ffmpeg.signal(libc::SIGSTOP);
        }
        Holding { jobs: self, ffmpeg }
    }
}

/// The ffmpeg converting, kept in [`Jobs::held`] while this lives.
struct Holding<'a> {
    jobs: &'a Jobs,
    /// Borrowed: it cannot be waited for (its number freed) while it is kept.
    ffmpeg: &'a Group,
}

impl Drop for Holding<'_> {
    fn drop(&mut self) {
        let mut hold = self.jobs.hold_state();
        // Stopped with the app, it goes on to its end: it is waited for next.
        if hold.group.take().is_some() && hold.on {
            self.ffmpeg.signal(libc::SIGCONT);
        }
    }
}

/// The app stops (`on`, Ctrl-Z) or is back: the ffmpeg converting a video stops with
/// it, which the terminal's stop does not reach (a process group of its own), and goes
/// on with it; the while it was stopped does not count as getting no further.
pub fn hold(on: bool) {
    JOBS.hold(on);
}

/// The app's jobs.
static JOBS: Jobs = Jobs::new(STALL);

/// The ffmpeg on this process's `PATH` that can convert, or what was found instead.
/// Runs it (twice, the first time) to ask: on a blocking thread, or on the command line.
fn converter_here() -> Result<Converter, Found> {
    let path = std::env::var_os("PATH");
    let found = crate::audio::find_on_path("ffmpeg", path.as_deref()).ok_or(Found::NoFfmpeg)?;
    // The program itself, not the link to it that `PATH` holds.
    let program = fs::canonicalize(&found).unwrap_or(found);
    let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
    if asked
        .as_ref()
        .is_none_or(|asked| asked.program != program || !asked.filters_listed)
    {
        // Not kept if ffmpeg did not answer: it is asked again next time.
        *asked = Some(ask(&program).ok_or(Found::NoH264)?);
    }
    match asked.as_ref() {
        Some(asked) if asked.h264 => Ok(Converter::new(program, asked.tone_map)),
        _ => Err(Found::NoH264),
    }
}

/// What converting comes to here, for `matrix-rat doctor`. Runs ffmpeg (see
/// [`converter_here`]).
pub fn found_here() -> Found {
    converter_here().map_or_else(|found| found, |converter| converter.found())
}

/// Asks `program` for its encoders and its filters; `None` if it did not answer.
fn ask(program: &Path) -> Option<Asked> {
    let list = |what: &str| match crate::clipboard::run_tool(
        &[program.to_str()?, "-hide_banner", what],
        LIST_MAX,
        Instant::now() + ASK_LIMIT,
    ) {
        Ran::Output(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Ran::Missing | Ran::Failed | Ran::TooLarge | Ran::TimedOut => None,
    };
    let encoders = list("-encoders")?;
    let filters = list("-filters");
    let has = |name| {
        filters
            .as_deref()
            .is_some_and(|filters| lists(filters, name))
    };
    Some(Asked {
        program: program.to_owned(),
        h264: lists(&encoders, "libx264"),
        tone_map: has("zscale") && has("tonemap"),
        filters_listed: filters.is_some(),
    })
}

impl TempVideo {
    /// A new private folder in `dir` (made if need be, owner-only), and in it a new,
    /// empty, owner-only file called `name`, for ffmpeg to write the converted video
    /// to. A name that is not one plain file name is not taken.
    pub(crate) fn create(dir: &Path, name: &str) -> io::Result<Self> {
        let plain = Path::new(name)
            .file_name()
            .is_some_and(|plain| plain == name);
        if !plain {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        crate::audio::private_dir(dir)?;
        let mut last = io::Error::from(io::ErrorKind::AlreadyExists);
        for _ in 0..8 {
            let folder = dir.join(format!("{FOLDER}{}", crate::audio::random_hex()));
            // Never one that is there already, nor a link someone else put there.
            match DirBuilder::new().mode(0o700).create(&folder) {
                Ok(()) => {
                    // Removed by `Drop` also if the file cannot be made.
                    let video = Self {
                        path: folder.join(name),
                        dir: folder,
                    };
                    OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .mode(0o600)
                        .open(&video.path)?;
                    return Ok(video);
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => last = err,
                Err(err) => return Err(err),
            }
        }
        Err(last)
    }
}

/// Removes the folders of converted videos an earlier run left in `dir` (it was killed
/// while one waited to be sent), with what is in them; by our own name only, and never
/// through a link. A folder that is not there is fine.
pub fn remove_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(FOLDER);
        // The kind of the entry itself: a link is no folder.
        if ours && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

impl Drop for TempVideo {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(&self.dir);
    }
}

/// What the look at a video came to.
enum Look {
    /// Nothing to convert (and what was found of ffmpeg, if it was looked for).
    Unchanged(Option<Found>),
    /// To be converted into `output`.
    Convert {
        converter: Converter,
        plan: Plan,
        length: Option<Duration>,
        output: TempVideo,
    },
    /// HEVC and ffmpeg there, but no file could be made for the result.
    NoFile,
}

/// Reads the boxes of `input` and, for HEVC, finds ffmpeg (with `find`) and makes the
/// file for the result in `dir`. Blocking.
fn look(
    input: &Path,
    dir: &Path,
    name: &str,
    find: impl FnOnce() -> Result<Converter, Found>,
) -> Look {
    let movie = open_file(input).and_then(|mut file| Movie::read_from(&mut file));
    let Some(movie) = movie.filter(Movie::hevc) else {
        return Look::Unchanged(None);
    };
    let converter = match find() {
        Ok(converter) => converter,
        Err(found) => return Look::Unchanged(Some(found)),
    };
    match TempVideo::create(dir, name) {
        Ok(output) => Look::Convert {
            plan: Plan::for_movie(&movie, &converter),
            converter,
            length: movie.duration,
            output,
        },
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "no file for a converted video");
            Look::NoFile
        }
    }
}

/// Looks at the video of `request` and converts it if it is HEVC, telling `news` how
/// it goes; the converted video is put in a new private folder in `dir`. Run it as a
/// task of its own: ffmpeg is started from it.
pub async fn run(request: Request, dir: PathBuf, news: UnboundedSender<Update>) {
    run_with(request, dir, news, &JOBS, converter_here).await;
}

/// [`run`], with the turns taken from `jobs` and ffmpeg found by `find` (a test's own
/// stand in for them).
async fn run_with(
    request: Request,
    dir: PathBuf,
    news: UnboundedSender<Update>,
    jobs: &'static Jobs,
    find: impl FnOnce() -> Result<Converter, Found> + Send + 'static,
) {
    let Request {
        id,
        input,
        name,
        limit,
        mut stop,
    } = request;
    let tell = |event: Event| {
        let _ = news.send(Update { id, event });
    };
    let source = input.clone();
    let looking = async {
        // The turn to look goes with the look, also if this job is stopped meanwhile.
        let my_look = jobs.looks.acquire().await;
        tokio::task::spawn_blocking(move || {
            let _my_look = my_look;
            look(&source, &dir, &name, find)
        })
        .await
    };
    let looked = tokio::select! {
        biased;
        // Told to stop, or the app's end of it is gone: a file made meanwhile goes with
        // the look's result.
        _ = &mut stop => return tell(Event::Stopped),
        looked = looking => looked,
    };
    let (converter, plan, length, output) = match looked {
        Ok(Look::Convert {
            converter,
            plan,
            length,
            output,
        }) => {
            tell(Event::Found(converter.found()));
            (converter, plan, length, output)
        }
        Ok(Look::Unchanged(found)) => {
            if let Some(found) = found {
                tell(Event::Found(found));
            }
            return tell(Event::Unchanged);
        }
        Ok(Look::NoFile) => return tell(Event::Failed),
        Err(_) => {
            tracing::warn!("looking at a video failed");
            return tell(Event::Failed);
        }
    };
    // In line for the turn (asked once), then its turn at once or after the jobs before
    // it; it says it waits only once it is in line. Told to stop meanwhile, it leaves
    // the line (the next one is not held up), and its file goes with `output`.
    let mut asking = std::pin::pin!(jobs.turn.acquire());
    let waited = match futures::FutureExt::now_or_never(asking.as_mut()) {
        Some(at_once) => at_once,
        None => {
            tell(Event::Waiting);
            tokio::select! {
                biased;
                _ = &mut stop => return tell(Event::Stopped),
                waited = &mut asking => waited,
            }
        }
    };
    // An error is a closed semaphore, which this one never is.
    let Ok(my_turn) = waited else {
        return tell(Event::Failed);
    };
    // Told to stop just as its turn came: no ffmpeg started for nothing.
    if !matches!(stop.try_recv(), Err(TryRecvError::Empty)) {
        return tell(Event::Stopped);
    }
    let mut ffmpeg = match start(&converter, &input, output.path(), plan) {
        Ok(ffmpeg) => ffmpeg,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not start ffmpeg to convert a video");
            return tell(Event::Failed);
        }
    };
    let first = Progress::default().percent(length);
    tell(Event::Progress(first));
    let watch = Watch {
        length,
        limit,
        stall: jobs.stall,
    };
    let followed = tokio::select! {
        biased;
        _ = &mut stop => None,
        followed = follow(&mut ffmpeg, watch, jobs, first, &tell) => Some(followed),
    };
    let ended = match followed {
        Some(Followed::Ended(succeeded)) => succeeded,
        // Its file goes as `output` is dropped, and the turn as ffmpeg has ended.
        None => {
            ffmpeg.put_down().await;
            return tell(Event::Stopped);
        }
        Some(Followed::TooLarge) => {
            ffmpeg.put_down().await;
            tracing::debug!("a converted video grew larger than can be sent");
            return tell(Event::TooLarge);
        }
        Some(Followed::Stalled) => {
            ffmpeg.put_down().await;
            tracing::debug!("ffmpeg got no further converting a video");
            return tell(Event::Failed);
        }
    };
    // ffmpeg has ended: the next one may start while this one's file is checked.
    drop(my_turn);
    if !ended {
        tracing::debug!("ffmpeg could not convert a video");
        return tell(Event::Failed);
    }
    let checked = tokio::task::spawn_blocking(move || {
        let size = h264_movie(output.path());
        (output, size)
    })
    .await;
    match checked {
        Ok((_, Some(size))) if size > limit => tell(Event::TooLarge),
        Ok((file, Some(size))) => tell(Event::Done(Converted { file, size })),
        Ok((_, None)) => {
            tracing::debug!("ffmpeg wrote no H.264 movie");
            tell(Event::Failed);
        }
        Err(_) => tell(Event::Failed),
    }
}

/// Opens `path` for reading if it is a file, never waiting: something else put in its
/// place meanwhile (a pipe) would otherwise hold the look up until someone writes to it.
fn open_file(path: &Path) -> Option<fs::File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

/// Starts ffmpeg on `input`: no shell, nothing to read, its progress on a pipe to here,
/// its errors nowhere, in a process group of its own.
fn start(converter: &Converter, input: &Path, output: &Path, plan: Plan) -> io::Result<Group> {
    let mut command = std::process::Command::new(&converter.program);
    #[cfg(test)]
    if let Some(script) = &converter.script {
        command.arg(script);
    }
    command
        .args(arguments(input, output, plan))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Group::spawn(command)
}

/// What ffmpeg is watched for while it converts.
#[derive(Clone, Copy)]
struct Watch {
    /// The movie's length, for the share done.
    length: Option<Duration>,
    /// The most bytes it may write.
    limit: u64,
    /// How long it may get no further.
    stall: Duration,
}

/// How following ffmpeg ended.
#[derive(Debug, PartialEq, Eq)]
enum Followed {
    /// It ended by itself: well (true) or not.
    Ended(bool),
    /// It wrote more than the limit. It is still running.
    TooLarge,
    /// It got no further for too long. It may still be running.
    Stalled,
}

/// Reads ffmpeg's progress until it ends, telling the share done whenever it changes
/// from what was told last (`told`), and waits for its end; or stops following it when
/// it writes more than it may, or gets no further for too long (a while the app was
/// stopped not counted: `jobs`, which also stop ffmpeg with the app meanwhile).
async fn follow(
    ffmpeg: &mut Group,
    watch: Watch,
    jobs: &Jobs,
    mut told: Option<u8>,
    tell: &impl Fn(Event),
) -> Followed {
    let out = ffmpeg.take_stdout();
    let held = jobs.holding(ffmpeg);
    if let Some(mut out) = out {
        let mut progress = Progress::default();
        let mut seen = (progress.done, progress.size);
        let mut deadline = Instant::now() + watch.stall;
        let mut line = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            // Until ffmpeg closes it: it has ended, or is about to.
            let read = match rt::timeout_at(deadline, out.read(&mut chunk)).await {
                Ok(Ok(read @ 1..)) => read,
                Ok(_) => break,
                Err(_) => match jobs.excused(deadline) {
                    Some(later) => {
                        deadline = later;
                        continue;
                    }
                    None => return Followed::Stalled,
                },
            };
            for &byte in &chunk[..read] {
                if byte != b'\n' {
                    if line.len() < LINE_MAX {
                        line.push(byte);
                    }
                    continue;
                }
                if progress.line(&String::from_utf8_lossy(&line)) {
                    if progress.size.is_some_and(|size| size > watch.limit) {
                        return Followed::TooLarge;
                    }
                    // It says how far it got also when it got no further.
                    if (progress.done, progress.size) != seen {
                        seen = (progress.done, progress.size);
                        deadline = Instant::now() + watch.stall;
                    }
                    let now = progress.percent(watch.length);
                    if now != told {
                        told = now;
                        tell(Event::Progress(now));
                    }
                }
                line.clear();
            }
        }
    }
    // It is waited for now: no longer stopped with the app.
    drop(held);
    let mut deadline = Instant::now() + watch.stall;
    loop {
        match rt::timeout_at(deadline, ffmpeg.wait()).await {
            Ok(status) => return Followed::Ended(status.is_ok_and(|status| status.success())),
            Err(_) => match jobs.excused(deadline) {
                Some(later) => deadline = later,
                None => return Followed::Stalled,
            },
        }
    }
}

/// The size of the file at `path` if it is a movie whose video is H.264, as ffmpeg was
/// told to write. Blocking.
fn h264_movie(path: &Path) -> Option<u64> {
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let movie = Movie::read_from(&mut file)?;
    (movie.codec == Some(*b"avc1") && size > 0).then_some(size)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
    use tokio::sync::oneshot;

    use super::*;
    use crate::movie::Hdr;
    use crate::movie::tests::iphone_mov;
    use crate::upload::tests::Scratch;

    const WAIT: Duration = Duration::from_secs(60);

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
                Event::Unchanged
                    | Event::Done(_)
                    | Event::Failed
                    | Event::TooLarge
                    | Event::Stopped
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

    /// A stand-in for ffmpeg called `name`: a shell script that notes its process number
    /// in `dir` (in `{name}.pid`), then does `body` (`$out` is the file it is to write).
    fn fake(dir: &Scratch, name: &str, body: &str) -> Converter {
        let at = dir.0.display();
        let script = format!(
            "for last; do :; done\nout=${{last#file:}}\n\
             echo $$ > '{at}/{name}.new' && mv '{at}/{name}.new' '{at}/{name}.pid'\n{body}\n"
        );
        let script = dir.file(&format!("{name}.sh"), script.as_bytes());
        Converter::for_test(script, false)
    }

    async fn number(path: &Path) -> libc::pid_t {
        let wait = async {
            loop {
                if let Ok(text) = fs::read_to_string(path)
                    && let Ok(number) = text.trim().parse()
                {
                    return number;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, wait)
            .await
            .expect("the program started")
    }

    /// Waited for: nothing of it is left.
    fn reaped(pid: libc::pid_t) -> bool {
        !Path::new(&format!("/proc/{pid}")).exists()
    }

    /// Whether a process runs: it is there and not a zombie waiting to be reaped.
    fn alive(pid: libc::pid_t) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| !matches!(state, 'Z' | 'X'))
        })
    }

    async fn stops_running(pid: libc::pid_t) -> bool {
        let wait = async {
            while alive(pid) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, wait).await.is_ok()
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
        static OWN: Jobs = Jobs::new(STALL);
        let (news, mut answers) = unbounded_channel();
        let inputs = [
            (1, h264),
            (2, text),
            (3, scratch.0.join("gone.mov")),
            (6, pipe),
        ];
        for (id, input) in inputs {
            let (request, _stop) = asked(id, input, "x.mp4");
            run_with(request, dir.clone(), news.clone(), &OWN, || {
                panic!("ffmpeg is not looked for")
            })
            .await;
            assert!(matches!(
                events(&mut answers, id).await[..],
                [Event::Unchanged]
            ));
        }
        for (id, found) in [(4, Found::NoFfmpeg), (5, Found::NoH264)] {
            let (request, _stop) = asked(id, hevc.clone(), "IMG_0042.mp4");
            run_with(request, dir.clone(), news.clone(), &OWN, move || Err(found)).await;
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
        static OWN: Jobs = Jobs::new(STALL);
        let (news, mut answers) = unbounded_channel();
        let (request, _stop) = asked(1, hevc.clone(), "IMG_0042.mp4");
        run_with(request, dir.clone(), news.clone(), &OWN, move || {
            Ok(converter)
        })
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
            run_with(request, dir.clone(), news.clone(), &OWN, move || {
                Ok(converter)
            })
            .await;
            let seen = events(&mut answers, id).await;
            assert!(matches!(seen.last(), Some(Event::Failed)), "{id}: {seen:?}");
            assert!(folders(&dir).is_empty());
        }
        // ffmpeg could not be started.
        let missing = Converter::new(scratch.0.join("no-such-ffmpeg"), true);
        let (request, _stop) = asked(5, hevc.clone(), "IMG_0042.mp4");
        run_with(request, dir.clone(), news.clone(), &OWN, move || {
            Ok(missing)
        })
        .await;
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
            run_with(request, dir.clone(), news.clone(), &OWN, move || {
                Ok(converter)
            })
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
        static OWN: Jobs = Jobs::new(STALL);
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
        let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, move || {
            Ok(converter)
        }));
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
        assert!(stops_running(number(&child).await).await);
        assert!(folders(&dir).is_empty());
        assert_eq!(OWN.turn.available_permits(), 1);
    }

    #[tokio::test]
    async fn ffmpeg_that_gets_no_further_is_stopped() {
        // A short while to get no further in, for the test.
        static OWN: Jobs = Jobs::new(Duration::from_secs(1));
        let scratch = Scratch::new("transcode-stall");
        let dir = scratch.0.join("run");
        let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
        let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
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
                move || Ok(converter),
            ));
            let pid = number(&scratch.0.join(format!("{name}.pid"))).await;
            let seen = events(&mut answers, id).await;
            assert!(matches!(seen.last(), Some(Event::Failed)), "{id}: {seen:?}");
            task.await.unwrap();
            assert!(reaped(pid), "{id}: ffmpeg was killed and waited for");
            assert!(folders(&dir).is_empty());
            assert_eq!(OWN.turn.available_permits(), 1);
        }
        // Slow, longer than that in all, but always a little further: converted.
        let body = format!(
            "for t in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15; do \
             echo out_time_us=${{t}}00000; echo progress=continue; sleep 0.1; done\n\
             echo progress=end\ncat '{}' > \"$out\"",
            made.display()
        );
        let converter = fake(&scratch, "ffmpeg4", &body);
        let (request, _stop) = asked(4, hevc, "IMG_0042.mp4");
        run_with(request, dir.clone(), news, &OWN, move || Ok(converter)).await;
        let seen = events(&mut answers, 4).await;
        assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
    }

    /// Whether a process is stopped (by a signal), and not just waiting.
    fn stopped(pid: libc::pid_t) -> bool {
        fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.trim_start().chars().next())
                .is_some_and(|state| state == 'T')
        })
    }

    async fn becomes_stopped(pid: libc::pid_t, wanted: bool) -> bool {
        let wait = async {
            while stopped(pid) != wanted {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(WAIT, wait).await.is_ok()
    }

    /// While the app is stopped (Ctrl-Z), so is the ffmpeg converting, which the
    /// terminal's stop does not reach (a process group of its own); that while does
    /// not count as getting no further. It goes on when the app is back.
    #[tokio::test]
    async fn ffmpeg_stops_with_the_app_and_goes_on_when_it_is_back() {
        // A short while to get no further in, for the test.
        static OWN: Jobs = Jobs::new(Duration::from_secs(1));
        let scratch = Scratch::new("transcode-hold");
        let dir = scratch.0.join("run");
        let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
        let made = scratch.file("made.mp4", &iphone_mov(b"avc1", false));
        let end = scratch.0.join("end");
        // Always a little further, until it is told to end.
        let body = format!(
            "t=1; while [ ! -e '{end}' ]; do echo out_time_us=${{t}}00000; \
             echo progress=continue; t=$((t+1)); sleep 0.05; done\n\
             echo progress=end\ncat '{made}' > \"$out\"",
            end = end.display(),
            made = made.display()
        );
        let converter = fake(&scratch, "ffmpeg", &body);
        let (news, mut answers) = unbounded_channel();
        let (request, _stop) = asked(1, hevc, "IMG_0042.mp4");
        let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, move || {
            Ok(converter)
        }));
        let pid = number(&scratch.0.join("ffmpeg.pid")).await;
        OWN.hold(true);
        assert!(becomes_stopped(pid, true).await);
        // Longer than it may get no further: it is not taken for stuck.
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(stopped(pid));
        while let Ok(update) = answers.try_recv() {
            assert!(
                matches!(update.event, Event::Found(_) | Event::Progress(_)),
                "{:?}",
                update.event
            );
        }
        OWN.hold(false);
        assert!(becomes_stopped(pid, false).await);
        fs::write(&end, b"").unwrap();
        let seen = events(&mut answers, 1).await;
        assert!(matches!(seen.last(), Some(Event::Done(_))), "{seen:?}");
        task.await.unwrap();
        assert!(reaped(pid));
        assert_eq!(OWN.turn.available_permits(), 1);
    }

    /// A while the app was stopped (Ctrl-Z) does not count: ffmpeg gets the whole
    /// while to go further from the app's return, not from what it did last.
    #[test]
    fn the_while_the_app_was_stopped_does_not_count() {
        static OWN: Jobs = Jobs::new(Duration::from_secs(10));
        // ffmpeg got further a second ago, and not since.
        let last = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        let deadline = last + Duration::from_secs(10);
        assert_eq!(OWN.excused(deadline), None);
        // While the app is stopped, never stuck.
        OWN.hold(true);
        let later = OWN.excused(deadline).unwrap();
        assert!(later > deadline);
        // Back: the whole while from then.
        OWN.hold(false);
        let back = OWN.excused(deadline).unwrap();
        assert!(back > deadline);
        assert!(back <= Instant::now() + Duration::from_secs(10));
        // That while passed with nothing new: stuck.
        assert_eq!(OWN.excused(back), None);
    }

    #[tokio::test]
    async fn one_video_is_looked_at_at_a_time() {
        static OWN: Jobs = Jobs::new(STALL);
        let scratch = Scratch::new("transcode-looks");
        let dir = scratch.0.join("run");
        let h264 = scratch.file("clip.mov", &iphone_mov(b"avc1", true));
        let (news, mut answers) = unbounded_channel();
        // Another job looks.
        let looking = OWN.looks.acquire().await.unwrap();
        let (request, _stop) = asked(1, h264.clone(), "x.mp4");
        let first = tokio::spawn(run_with(request, dir.clone(), news.clone(), &OWN, || {
            panic!("ffmpeg is not looked for")
        }));
        let (request, stop) = asked(2, h264, "x.mp4");
        let second = tokio::spawn(run_with(request, dir.clone(), news, &OWN, || {
            panic!("ffmpeg is not looked for")
        }));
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

    #[tokio::test]
    async fn a_job_told_to_stop_as_its_turn_comes_starts_no_ffmpeg() {
        static OWN: Jobs = Jobs::new(STALL);
        let scratch = Scratch::new("transcode-stop-at-turn");
        let dir = scratch.0.join("run");
        let hevc = scratch.file("IMG_0042.MOV", &iphone_mov(b"hvc1", true));
        let converter = fake(&scratch, "ffmpeg", "echo progress=end");
        // Another job converts.
        let converting = OWN.turn.acquire().await.unwrap();
        let (news, mut answers) = unbounded_channel();
        let (request, stop) = asked(1, hevc, "IMG_0042.mp4");
        let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, move || {
            Ok(converter)
        }));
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
        static OWN: Jobs = Jobs::new(STALL);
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
            let job = run_with(request, dir.clone(), news, &OWN, move || Ok(converter));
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
            assert!(stops_running(started).await, "what it started is gone too");
            assert!(folders(&dir).is_empty(), "its file is removed");
        }

        // The task dropped (the app ended): nothing is left either.
        let converter = fake(&scratch, "ffmpeg", "exec sleep 60");
        let (news, _answers) = unbounded_channel();
        let (request, _stop) = asked(2, hevc, "IMG_0042.mp4");
        let _ = fs::remove_file(&pid_file);
        let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, move || {
            Ok(converter)
        }));
        let pid = number(&pid_file).await;
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(stops_running(pid).await, "ffmpeg is killed");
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
        static OWN: Jobs = Jobs::new(STALL);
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
            let task = tokio::spawn(run_with(request, dir.clone(), news, &OWN, move || {
                Ok(converter)
            }));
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
            if !lists(&listing, encoder) {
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
}
