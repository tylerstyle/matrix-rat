//! Converting on this machine: ffmpeg found on `PATH` and asked once what it can do,
//! the private file the converted video is written to, and the job that looks at a
//! video and converts it.
//!
//! The job is a task of its own on the async threads. Reading the video's boxes and making
//! the file are done on a blocking thread; ffmpeg is started from the task, as every
//! program the app starts ([`crate::child`]). What it says of errors goes nowhere: it
//! could name the file.
//!
//! The jobs take their turns ([`JOBS`]): one looks at its video at a time, and one
//! converts at a time; the others wait in line, in the order they asked. ffmpeg is
//! stopped once it has written more than can be sent, or got no further for a long
//! while ([`Stall`]).

use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot::error::TryRecvError;
use tokio::task::{JoinError, spawn_blocking};

use super::find::converter_here;
use super::{
    Converted, Converter, Event, Found, Plan, Progress, Request, TempVideo, Update, arguments,
};
use crate::child::{Group, Holds, PROGRAMS, Stall};
use crate::movie::Movie;
use crate::paths::private_files::{
    self, Leftover, create_new, new_folder, private_dir, random_hex,
};

/// The most of one progress line that is kept; ffmpeg's are a few dozen bytes.
const LINE_MAX: usize = 1024;
/// How the private folders of converted videos start.
const FOLDER: &str = "video-";
/// How long ffmpeg may get no further (neither in the movie nor in bytes written)
/// before it is taken for stuck and stopped. It says how far it got twice a second, and
/// even a slow machine writes something in this time.
const STALL: Duration = Duration::from_secs(120);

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
    /// What stops the ffmpeg converting with the app.
    holds: &'static Holds,
}

impl Jobs {
    const fn new(stall: Duration, holds: &'static Holds) -> Self {
        Self {
            looks: Semaphore::const_new(1),
            turn: Semaphore::const_new(1),
            stall,
            holds,
        }
    }
}

/// The app's jobs.
static JOBS: Jobs = Jobs::new(STALL, &PROGRAMS);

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
        private_dir(dir)?;
        let folder = new_folder(|_| dir.join(format!("{FOLDER}{}", random_hex())))?;
        // Removed by `Drop` also if the file cannot be made.
        let video = Self {
            path: folder.join(name),
            dir: folder,
        };
        create_new(&video.path)?;
        Ok(video)
    }
}

/// Removes the folders of converted videos an earlier run left in `dir` (it was killed
/// while one waited to be sent), with what is in them; by our own name only.
pub fn remove_leftovers(dir: &Path) {
    private_files::remove_leftovers(dir, Leftover::Folders, &[FOLDER]);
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
/// file for the result in `dir`; an error if one of the two panicked. It takes the turn to
/// look, which goes with the work on the blocking threads: that goes on also if this is
/// dropped meanwhile.
async fn look<F>(
    jobs: &'static Jobs,
    input: PathBuf,
    dir: PathBuf,
    name: String,
    find: impl FnOnce() -> F,
) -> Result<Look, JoinError>
where
    F: Future<Output = Result<Converter, Found>>,
{
    let my_look = jobs.looks.acquire().await;
    let (my_look, movie) = spawn_blocking(move || {
        let movie = open_file(&input).and_then(|mut file| Movie::read_from(&mut file));
        (my_look, movie)
    })
    .await?;
    let Some(movie) = movie.filter(Movie::hevc) else {
        return Ok(Look::Unchanged(None));
    };
    let converter = match find().await {
        Ok(converter) => converter,
        Err(found) => return Ok(Look::Unchanged(Some(found))),
    };
    spawn_blocking(move || {
        let _my_look = my_look;
        match TempVideo::create(&dir, &name) {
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
    })
    .await
}

/// Looks at the video of `request` and converts it if it is HEVC, telling `news` how
/// it goes; the converted video is put in a new private folder in `dir`. Run it as a
/// task of its own: ffmpeg is started from it.
pub async fn run(request: Request, dir: PathBuf, news: UnboundedSender<Update>) {
    run_with(request, dir, news, &JOBS, converter_here).await;
}

/// [`run`], with the turns taken from `jobs` and ffmpeg found by `find` (a test's own
/// stand in for them).
async fn run_with<F>(
    request: Request,
    dir: PathBuf,
    news: UnboundedSender<Update>,
    jobs: &'static Jobs,
    find: impl FnOnce() -> F,
) where
    F: Future<Output = Result<Converter, Found>>,
{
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
    let looking = look(jobs, input.clone(), dir, name, find);
    let looked = tokio::select! {
        biased;
        // Told to stop, or the app's end of it is gone: an ffmpeg being asked is killed,
        // and a file made meanwhile goes with the look's result.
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
    let waited = match crate::wakers::now(asking.as_mut()).await {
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
    let mut ffmpeg = match start(&converter, &input, output.path(), plan, jobs.holds) {
        Ok(ffmpeg) => ffmpeg,
        Err(err) => {
            tracing::debug!(why = %crate::logsafe::kind(&err), "could not start ffmpeg to convert a video");
            return tell(Event::Failed);
        }
    };
    let first = Progress::default().percent(length);
    tell(Event::Progress(first));
    let watch = Watch { length, limit };
    let stall = jobs.holds.stall(jobs.stall);
    let followed = tokio::select! {
        biased;
        _ = &mut stop => None,
        followed = follow(&mut ffmpeg, watch, stall, first, &tell) => Some(followed),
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
    let checked = spawn_blocking(move || {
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

/// Starts ffmpeg on `input`: nothing to read, its progress on a pipe to here, its errors
/// nowhere, held with the app by `holds`.
fn start(
    converter: &Converter,
    input: &Path,
    output: &Path,
    plan: Plan,
    holds: &'static Holds,
) -> io::Result<Group> {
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
    Group::spawn_held_by(command, holds)
}

/// What ffmpeg is watched for while it converts.
#[derive(Clone, Copy)]
struct Watch {
    /// The movie's length, for the share done.
    length: Option<Duration>,
    /// The most bytes it may write.
    limit: u64,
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
/// it writes more than it may, or gets no further for too long (`stall`).
async fn follow(
    ffmpeg: &mut Group,
    watch: Watch,
    mut stall: Stall,
    mut told: Option<u8>,
    tell: &impl Fn(Event),
) -> Followed {
    if let Some(mut out) = ffmpeg.take_stdout() {
        let mut progress = Progress::default();
        let mut seen = (progress.done, progress.size);
        let mut line = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let read = tokio::select! {
                // What it said counts before the time does.
                biased;
                read = out.read(&mut chunk) => match read {
                    Ok(read @ 1..) => read,
                    // It closed its output: it has ended, or is about to.
                    _ => break,
                },
                () = stall.over() => return Followed::Stalled,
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
                        stall.renew();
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
    stall.renew();
    tokio::select! {
        biased;
        ended = ffmpeg.wait() => Followed::Ended(ended.is_ok_and(|status| status.success())),
        () = stall.over() => Followed::Stalled,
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
mod tests;
