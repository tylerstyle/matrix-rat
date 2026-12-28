//! Big and spilled browser files. Files larger than
//! [`crate::files::BIG_FILE`] (20 MB), as well as smaller files that spill past the
//! browser's 20 MB cumulative in-memory batch budget, are never read whole into wasm:
//! their slices are read one after another from the browser's `File` instead, encrypted
//! as they come in an encrypted room (AES-CTR with the SHA-256 of what goes out kept as
//! it goes: the SDK's own `AttachmentEncryptor`), and gathered outside the app's memory,
//! in a `Blob` the browser keeps. That is uploaded on its own, around the send queue; the
//! message about it then goes through the send queue as any other. Text written meanwhile
//! goes out at once, and the file lands when it is done.
//!
//! An upload lives while the page does: the file is the page's, and a reload loses it.
//! Trying again reuses it while the page lives (the app sends [`BigUploadCmd::Start`]
//! again). So that a page closed or killed meanwhile does not lose it without a trace,
//! the uploads under way are noted in the store of the login (encrypted, as the store
//! is): the next start tells what did not finish ([`take_interrupted`]). Cancelled
//! before its message is in the send queue, nothing is sent; once it is there it goes,
//! and the answer to the cancel says so ([`BigUploadState::Cancelled`]).
//!
//! While the page is paused, or another one has its place, no upload begins and no session is
//! renewed for one: it waits ([`Door::opens`]). What is on its way then may arrive.
//!
//! The slices, the encryption, the upload's answer and the message are here, on both
//! targets (natively only tests make a big file, [`MemoryIo`]); reading the browser's
//! file, the `Blob` and the upload with XMLHttpRequest are in `browser`.

#[cfg(target_family = "wasm")]
mod browser;

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use matrix_sdk::Client;
use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::ruma::events::room::message::{
    AudioInfo, AudioMessageEventContent, FileInfo, FileMessageEventContent,
    ImageMessageEventContent, MessageType, RoomMessageEventContentWithoutRelation,
    TextMessageEventContent, VideoInfo, VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{EncryptedFile, ImageInfo, MediaSource, ThumbnailInfo};
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk_base::crypto::AttachmentEncryptor;
use matrix_sdk_ui::timeline::Timeline;
use tokio::sync::oneshot;

use super::direct::Door;
use super::lanes::{Answer, Lanes, Rest, Turn};
use super::rooms::to_send::placed;
use super::{MatrixEvent, on_server};
use crate::files::PickedFile;
use crate::format::Outgoing;
use crate::locks::lock_or_recover;
use crate::logsafe;
use crate::movie::{self, Movie};
use crate::picture_metadata::{self, Metadata, What};
use crate::rt::{self, JoinSet};
#[cfg(any(target_family = "wasm", test))]
use crate::text::sanitize_line;
use crate::text::truncate;
use crate::upload::{self, BigFile, Thumbnail};

/// How much of a file is read, encrypted and gathered at a time: a few megabytes. AES
/// runs at some tens of megabytes a second in the browser (no help from the processor
/// there), so a slice holds the page's thread for tens of milliseconds at most.
const SLICE: usize = 2 * 1024 * 1024;
/// The most of a video's `moov` box that is read to learn its size and length: a
/// phone's is well under a megabyte for an hour of video.
const MAX_MOOV: u64 = 8 << 20;
/// Content type of what goes out of an encrypted room: no one but its members can tell.
const ENCRYPTED_TYPE: &str = "application/octet-stream";
/// Why an upload failed when the server refused the session, even after it was renewed.
const SESSION_REFUSED: &str = "the server did not accept this session";
/// The most of the server's answer to an upload that is read.
#[cfg(any(target_family = "wasm", test))]
const MAX_ANSWER: usize = 64 * 1024;
/// How long the end of a session waits for an upload whose message is being handed to
/// the send queue to learn whether it is in it: the store's write, a moment.
const QUEUEING_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How often that wait looks again.
const QUEUEING_LOOK: std::time::Duration = std::time::Duration::from_millis(20);

/// What the app asks of a big upload.
pub enum BigUploadCmd {
    /// Sends `file` to `room_id` (to a thread in it when the command comes in a
    /// `MatrixCmd::InThread`), with the caption and the reply. Answered with
    /// [`BigUploadUpdate`]s, the last of them [`BigUploadState::Sent`] or
    /// [`BigUploadState::Failed`]. Sent again with the next `attempt` to try again.
    Start {
        /// The app's number for this upload.
        upload: u64,
        attempt: u32,
        room_id: String,
        file: PickedFile,
        /// Text that goes with the file.
        caption: Option<Outgoing>,
        /// Event id of the message it answers.
        reply_to: Option<String>,
        /// Whether a picture goes without its metadata, as the setting is at this attempt.
        metadata: Metadata,
    },
    /// Stops the upload, if its message is not in the send queue yet: then nothing is
    /// sent. Answered with [`BigUploadState::Cancelled`], the last word on it, which
    /// says whether the message had gone to the queue already.
    Cancel { upload: u64 },
    /// Files of `room_id` the app holds back for now, to go in their turn (pick order):
    /// noted as under way, so that a page closed before they go has them told at the
    /// next start, as uploads cut off. Not answered. One command for all the files held
    /// back at once: a paused tab holds only a few commands.
    Waiting {
        room_id: String,
        files: Vec<WaitingFile>,
    },
    /// The files noted as `Waiting` under these numbers are in the send queue (or their
    /// upload started), or were put away: no longer noted. Not answered.
    Forget { uploads: Vec<u64> },
    /// The app told the user of the uploads a page cut off
    /// ([`super::MatrixEvent::BigUploadsInterrupted`]): they are no longer kept for the
    /// next start. Not answered.
    Told,
    /// After a pause, in which the worker may have dropped what it was told of big
    /// uploads (it holds only so many commands then): only these numbers stay noted as
    /// under way, besides uploads that run here. The note is written again in any case
    /// (a write may have been held back by the write fence). Not answered.
    Keep { uploads: Vec<u64> },
}

/// A file noted as waiting its turn (see [`BigUploadCmd::Waiting`]).
pub struct WaitingFile {
    /// The app's number for it: an upload's, or one of its own for a file waiting behind
    /// an upload or to be read from the disk.
    pub upload: u64,
    pub name: String,
    pub size: u64,
}

/// Hand-written: the room, the file's name, the caption and the message replied to are
/// the user's; the numbers and the size say enough.
impl std::fmt::Debug for BigUploadCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start {
                upload,
                attempt,
                file,
                caption,
                reply_to,
                ..
            } => write!(
                f,
                "Start(upload {upload}, attempt {attempt}, {} bytes, caption: {}, reply: {})",
                file.size(),
                caption.is_some(),
                reply_to.is_some()
            ),
            Self::Cancel { upload } => write!(f, "Cancel(upload {upload})"),
            Self::Waiting { files, .. } => write!(f, "Waiting({} files)", files.len()),
            Self::Forget { uploads } => write!(f, "Forget({} files)", uploads.len()),
            Self::Told => f.write_str("Told"),
            Self::Keep { uploads } => write!(f, "Keep({} files)", uploads.len()),
        }
    }
}

/// How a big upload goes, as the worker tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BigUploadUpdate {
    pub upload: u64,
    /// The attempt this is about: what an earlier one says is out of date.
    pub attempt: u32,
    pub state: BigUploadState,
}

/// Where a big upload is.
#[derive(Clone, PartialEq, Eq)]
pub enum BigUploadState {
    /// Its slices are being read and encrypted (an encrypted room).
    Encrypting,
    /// `sent` bytes of `total` are with the server.
    Uploading { sent: u64, total: u64 },
    /// Uploaded, and the message about it handed to the send queue: it shows in the
    /// timeline as any message of ours on its way.
    Sent,
    /// It could not be sent: why, in a few words for the user (they may come from the
    /// server: never logged).
    Failed(String),
    /// The answer to a [`BigUploadCmd::Cancel`]: `sent` when the message had been
    /// handed to the send queue already, and goes out; else nothing was sent. A queued
    /// message is not taken back: the send queue's `abort` (matrix-sdk 0.21.0) answers
    /// the same whether it was still waiting or already on its way, and one on its way
    /// is sent and then deleted, which the room sees.
    Cancelled { sent: bool },
    /// The session ended while the message about it was being handed to the send queue, and
    /// that took too long to wait for: if the queue has it, it goes out at the next start.
    /// Also the answer to a cancel that came meanwhile.
    Unsure,
}

/// Hand-written: a reason may be the server's words.
impl std::fmt::Debug for BigUploadState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Encrypting => f.write_str("Encrypting"),
            Self::Uploading { sent, total } => write!(f, "Uploading({sent}/{total})"),
            Self::Sent => f.write_str("Sent"),
            Self::Failed(_) => f.write_str("Failed"),
            Self::Cancelled { sent } => write!(f, "Cancelled(sent: {sent})"),
            Self::Unsure => f.write_str("Unsure"),
        }
    }
}

/// Says that the upload numbered `upload` is at `state`.
fn update(upload: u64, attempt: u32, state: BigUploadState) -> MatrixEvent {
    MatrixEvent::BigUpload(BigUploadUpdate {
        upload,
        attempt,
        state,
    })
}

/// The big uploads of the session.
pub struct BigUploads {
    client: Client,
    events: crate::matrix::MatrixEventTx,
    under_way: UnderWay,
    tasks: JoinSet<()>,
    /// The uploads by their numbers: what stops each, and where it is. One whose message
    /// is in the send queue is kept after its task ended, for a cancel that crossed the
    /// news of it on its way to the app.
    running: HashMap<u64, Running>,
}

/// An upload of the session.
struct Running {
    attempt: u32,
    task: rt::AbortHandle,
    control: Arc<Control>,
    /// Of its message, in the lane of its room.
    rest: Rest,
}

impl Running {
    /// Stops it, if that still can be done, and says whether its message went to the send queue
    /// (see [`Control::cancel`]). It does not wait in its lane any longer, nor holds it up.
    fn stop(&self, lanes: &Lanes) -> Option<bool> {
        let sent = self.control.cancel()?;
        if !sent {
            self.task.abort();
            lanes.take_out(&self.rest);
        }
        Some(sent)
    }
}

impl BigUploads {
    pub fn new(client: Client, events: crate::matrix::MatrixEventTx) -> Self {
        Self {
            under_way: UnderWay::new(client.clone()),
            client,
            events,
            tasks: JoinSet::new(),
            running: HashMap::new(),
        }
    }

    /// Starts an upload into `timeline` (the room's, or the thread's the command was
    /// for). Another attempt at the same one stops what may be left of the last. It is
    /// noted as under way before this returns: a cancel, which the worker takes after
    /// it, then always finds the note to remove (noted by the upload's task, the note
    /// could come after the cancel, and stay). In `lanes` the message about the file waits for what
    /// was sent in its room before; its bytes wait at the `door`.
    pub(super) async fn start(
        &mut self,
        command: Started,
        timeline: Arc<Timeline>,
        lanes: Lanes,
        door: Door,
    ) {
        while self.tasks.try_join_next().is_some() {}
        self.running.retain(|_, running| {
            !running.task.is_finished() || running.control.step() == Step::Queued
        });
        if let Some(earlier) = self.running.remove(&command.upload) {
            earlier.stop(&lanes);
        }
        let client = self.client.clone();
        let events = self.events.clone();
        let under_way = self.under_way.clone();
        let (upload, attempt) = (command.upload, command.attempt);
        under_way
            .note(Noted {
                upload,
                room_id: timeline.room().room_id().to_string(),
                name: noted_name(command.file.name()),
                size: command.file.size(),
                waiting: false,
                handed: false,
            })
            .await;
        let control = Arc::new(Control::default());
        let rest = Rest::of(1);
        let task = self.tasks.spawn({
            let (control, rest) = (Arc::clone(&control), rest.clone());
            async move {
                let tell = |state| {
                    let _ = events.send(update(upload, attempt, state));
                };
                let ended = send(
                    &client,
                    &timeline,
                    command,
                    &tell,
                    (&control, rest),
                    (&door, &lanes, &events, &under_way),
                )
                .await;
                let told = ended.unwrap_or_else(|reason| {
                    let state = control.end(Err(reason))?;
                    tell(state.clone());
                    Some(state)
                });
                // Told first: the task may be stopped while the note is written (the
                // session's end then forgets the note of one whose message is in the send
                // queue, `Self::stop`, and writes again what a write cut short left out,
                // `Notes::unwritten`).
                match told {
                    // Nothing is left to tell at the next start.
                    Some(BigUploadState::Sent | BigUploadState::Cancelled { .. }) => {
                        under_way.forget(upload).await;
                    }
                    // Its page may still go before it is tried again or put away.
                    Some(_) => under_way.handed(upload, false).await,
                    None => {}
                }
            }
        });
        self.running.insert(
            upload,
            Running {
                attempt,
                task,
                control,
                rest,
            },
        );
    }

    /// Answers a start that could not even begin.
    pub fn refuse(&self, upload: u64, attempt: u32, reason: &str) {
        tracing::warn!("a big upload could not start");
        let failed = BigUploadState::Failed(reason.to_owned());
        let _ = self.events.send(update(upload, attempt, failed));
    }

    /// Stops the upload numbered `upload` if its message is not in the send queue yet:
    /// what was gathered is dropped (the browser's upload with it), and nothing is
    /// sent. Answers whether its message went to the queue; for one whose message is
    /// being handed to it right now, its task answers once that is done. Either way the
    /// user is done with it: it is no longer noted as under way.
    pub(super) async fn cancel(&mut self, upload: u64, lanes: &Lanes) {
        let Some(running) = self.running.get(&upload) else {
            // Never started, or ended without a message (a failed one put away).
            self.cancelled(upload, 0, false);
            self.under_way.forget(upload).await;
            return;
        };
        let Some(sent) = running.stop(lanes) else {
            return;
        };
        let attempt = running.attempt;
        self.running.remove(&upload);
        self.cancelled(upload, attempt, sent);
        self.under_way.forget(upload).await;
    }

    /// Files of `room_id` wait their turn (see [`BigUploadCmd::Waiting`]): noted as under
    /// way, each under its own name only.
    pub async fn note_waiting(&self, room_id: &str, files: Vec<WaitingFile>) {
        let noted = files
            .into_iter()
            .map(|file| Noted {
                upload: file.upload,
                room_id: room_id.to_owned(),
                name: noted_name(&file.name),
                size: file.size,
                waiting: true,
                handed: false,
            })
            .collect();
        self.under_way.note_all(noted).await;
    }

    /// The worker's write fence (`H1` / `M1`): while it is up (a frozen page, or one
    /// another took the session from), nothing is written to the store. Set before any
    /// upload starts: each takes it along.
    pub(super) fn set_write_fence(&mut self, fence: Arc<AtomicBool>) {
        self.under_way.fence = fence;
    }

    /// Files noted as waiting went on, or were put away (see [`BigUploadCmd::Forget`]).
    pub async fn forget_waiting(&self, uploads: &[u64]) {
        self.under_way.forget_all(uploads).await;
    }

    /// The notes of files that waited their turn and now go as a send of files, by the
    /// place of each in the send (`MatrixCmd::SendFiles`'s `noted`).
    pub(super) fn sent_notes(&self, noted: Vec<u64>) -> SentNotes {
        SentNotes {
            under_way: self.under_way.clone(),
            left: Arc::new(std::sync::Mutex::new(noted.into_iter().map(Some).collect())),
        }
    }

    /// For the tests: no note changes while what this gives is held. With it, how often notes
    /// were asked to be forgotten so far.
    #[cfg(test)]
    pub(super) async fn hold_notes(
        &self,
    ) -> (impl Sized + use<>, Arc<std::sync::atomic::AtomicUsize>) {
        let held = Arc::clone(&self.under_way.noted).lock_owned().await;
        (held, Arc::clone(&self.under_way.forgets))
    }

    /// After a pause, only `uploads` and those running here stay noted (see
    /// [`BigUploadCmd::Keep`]).
    pub async fn keep(&self, uploads: &[u64]) {
        let mut kept = uploads.to_vec();
        kept.extend(self.running.keys().copied());
        self.under_way.keep(&kept).await;
    }

    /// The app told of the uploads a page cut off (see [`BigUploadCmd::Told`]): they are
    /// no longer kept.
    pub async fn told(&self) {
        if fenced(&self.under_way.fence) {
            return;
        }
        if let Err(err) = self.client.state_store().remove_custom_value(UNTOLD).await {
            tracing::warn!(why = %logsafe::kind(&err), "could not clear the big uploads told of");
        }
    }

    fn cancelled(&self, upload: u64, attempt: u32, sent: bool) {
        let cancelled = BigUploadState::Cancelled { sent };
        let _ = self.events.send(update(upload, attempt, cancelled));
    }

    /// At the end of the session: every upload stops, nothing more is sent. Those not
    /// sent stay noted: the next start tells of them. One whose message is in the send
    /// queue already goes out: its note goes, also where its task, stopped now, had not
    /// removed it yet. One whose message is being handed to the send queue right now may
    /// be in it already: it is given [`QUEUEING_WAIT`] to learn whether it is. What is
    /// still being handed over then is given up ([`BigUploadState::Unsure`]), and stays
    /// noted: the next start says of it, too, that it may have been sent.
    pub async fn stop(&mut self) {
        let handing = async {
            while self
                .running
                .values()
                .any(|running| matches!(running.control.step(), Step::Queueing { .. }))
            {
                rt::sleep(QUEUEING_LOOK).await;
            }
        };
        let _ = rt::timeout(QUEUEING_WAIT, handing).await;
        let queued: Vec<u64> = self
            .running
            .iter()
            .filter(|(_, running)| running.control.step() == Step::Queued)
            .map(|(upload, _)| *upload)
            .collect();
        self.running.clear();
        self.tasks.abort_all();
        // (It may be the store that is slow, or stuck.)
        let _ = rt::timeout(QUEUEING_WAIT, self.under_way.forget_all(&queued)).await;
    }

    /// The uploads noted as under way, by number and name, as they are right now.
    #[cfg(test)]
    pub(super) fn noted(&self) -> Vec<(u64, String)> {
        self.under_way
            .noted
            .try_lock()
            .map(|notes| {
                notes
                    .all
                    .iter()
                    .map(|noted| (noted.upload, noted.name.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A file's name as it is noted, and told at the next start: what the browser says
/// may carry a path or control characters, and is of any length (in columns, and in
/// bytes: characters of no width take none).
pub(crate) fn noted_name(name: &str) -> String {
    let mut name = truncate(&upload::bytes_name(name), MAX_NOTED_NAME);
    if name.len() > MAX_NOTED_NAME_BYTES {
        let cut = name.floor_char_boundary(MAX_NOTED_NAME_BYTES - '…'.len_utf8());
        name.truncate(cut);
        name.push('…');
    }
    name
}

/// Where an upload is, for a cancel: until its message is handed to the send queue it
/// can be stopped, and nothing is sent; from then on it goes. The task and a cancel each
/// take the step under the lock, so that one of them is first: never held across a wait.
#[derive(Default)]
struct Control(std::sync::Mutex<Step>);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Reading, encrypting, uploading: a cancel stops it, and nothing is sent.
    #[default]
    Uploading,
    /// Its message is being handed to the send queue: it is not stopped there (it may
    /// be in the queue already), and `cancel` says a cancel came meanwhile.
    Queueing { cancel: bool },
    /// Its message is in the send queue: it goes out.
    Queued,
    /// Nothing more is to be said of it: it failed, was cancelled, or a cancel was
    /// answered.
    Ended,
}

impl Control {
    fn step(&self) -> Step {
        self.0.lock().map_or(Step::Ended, |step| *step)
    }

    /// The task is about to hand the message to the send queue: whether it may (no
    /// cancel came first).
    fn begin_queueing(&self) -> bool {
        let Ok(mut step) = self.0.lock() else {
            return false;
        };
        if *step != Step::Uploading {
            return false;
        }
        *step = Step::Queueing { cancel: false };
        true
    }

    /// A cancel came: whether the message went to the queue, if that is known now (the
    /// task is to be stopped when it did not); `None` while it is being handed over,
    /// when the task answers once that is done.
    fn cancel(&self) -> Option<bool> {
        let Ok(mut step) = self.0.lock() else {
            return Some(false);
        };
        match *step {
            Step::Uploading | Step::Ended => {
                *step = Step::Ended;
                Some(false)
            }
            Step::Queueing { .. } => {
                *step = Step::Queueing { cancel: true };
                None
            }
            Step::Queued => {
                *step = Step::Ended;
                Some(true)
            }
        }
    }

    /// The lane ended without a word on what became of the message: whether it was being handed
    /// over then. (The app has been told that it may be in the queue.)
    fn unsure(&self) -> bool {
        let Ok(mut step) = self.0.lock() else {
            return false;
        };
        let unsure = matches!(*step, Step::Queueing { .. });
        if unsure {
            *step = Step::Ended;
        }
        unsure
    }

    /// The upload's end, with `outcome`: what to tell the app, if anything is left to tell
    /// (nothing after a cancel that stopped it).
    fn end(&self, outcome: Result<(), String>) -> Option<BigUploadState> {
        let Ok(mut step) = self.0.lock() else {
            return None;
        };
        let state = match (*step, outcome) {
            (Step::Ended | Step::Queued, _) => return None,
            (Step::Queueing { cancel: true }, outcome) => BigUploadState::Cancelled {
                sent: outcome.is_ok(),
            },
            (Step::Uploading | Step::Queueing { cancel: false }, Ok(())) => {
                *step = Step::Queued;
                return Some(BigUploadState::Sent);
            }
            (Step::Uploading | Step::Queueing { cancel: false }, Err(reason)) => {
                BigUploadState::Failed(reason)
            }
        };
        *step = Step::Ended;
        Some(state)
    }
}

// ----- what is under way, in the store ------------------------------------------------

/// Where the uploads under way are noted in the store of the login.
const UNDER_WAY: &[u8] = b"matrix-rat.big-uploads-under-way";
/// Where those a page cut off are kept from the start that found them until the app
/// has told of them ([`BigUploadCmd::Told`]): a page closed in between has them told at
/// the next start.
const UNTOLD: &[u8] = b"matrix-rat.big-uploads-untold";
/// The most uploads noted: a page sends one at a time, others (and files picked after
/// them) waiting their turn. Well within [`MAX_NOTE_BYTES`], with the longest names.
/// Past it, the oldest waiting one makes room; an upload that started never does.
/// Those left out are counted.
const MAX_NOTED: usize = 32;
/// The most uploads counted past those noted.
const MAX_UNNOTED: usize = 1024;
/// The most of a file's name that is noted, in columns,
const MAX_NOTED_NAME: usize = 200;
/// and in bytes: characters that take no room would make a name of a few columns long.
const MAX_NOTED_NAME_BYTES: usize = 4 * MAX_NOTED_NAME;
/// The most of the note that is read back: far more than [`MAX_NOTED`] notes take. Of
/// a longer one (written by something else), what fits is read.
const MAX_NOTE_BYTES: usize = 64 * 1024;

/// An upload under way, as noted in the store.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Noted {
    upload: u64,
    room_id: String,
    name: String,
    size: u64,
    /// A file waiting its turn, never started ([`BigUploadCmd::Waiting`]). A note
    /// without it is of an upload that started.
    #[serde(default)]
    waiting: bool,
    /// The message about it was being handed to the send queue: it may have been sent.
    #[serde(default)]
    handed: bool,
}

/// A big upload that a closed or killed page cut off: the room it was going to, and the
/// file's name and size.
#[derive(Clone, PartialEq, Eq)]
pub struct Interrupted {
    pub room_id: String,
    pub name: String,
    pub size: u64,
    /// It was waiting its turn and never started: a file, not an upload cut off.
    pub waiting: bool,
    /// Its message may be in the send queue, and goes out then.
    pub maybe_sent: bool,
}

/// Hand-written: the room and the name are the user's.
impl std::fmt::Debug for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Interrupted({} bytes)", self.size)
    }
}

/// The uploads under way in this session. Each change writes them whole, one change at
/// a time (the lock is held across the write), so the store has them as they are.
#[derive(Clone)]
struct UnderWay {
    client: Client,
    noted: Arc<tokio::sync::Mutex<Notes>>,
    /// The worker's write fence ([`BigUploads::set_write_fence`]).
    fence: Arc<AtomicBool>,
    /// How often notes were asked to be forgotten, also while [`Self::noted`] is held.
    #[cfg(test)]
    forgets: Arc<std::sync::atomic::AtomicUsize>,
}

/// The uploads under way: those noted, and those past [`MAX_NOTED`], only counted.
#[derive(Default)]
struct Notes {
    all: Vec<Noted>,
    /// The numbers of those only counted (the oldest go past [`MAX_UNNOTED`]): one that
    /// ends is counted no more.
    unnoted: VecDeque<u64>,
    /// The store may not hold the notes as they are here: the last write was held back
    /// by the fence, failed, or was cut short (its task stopped at the end of a session,
    /// as the browser's store reads before it writes). The next change is written even
    /// where it changes nothing here: a forget the end of a session says again then
    /// reaches the store.
    unwritten: bool,
}

impl Notes {
    /// `upload` is under way, but not noted: it is counted.
    fn left_out(&mut self, upload: u64) {
        if self.unnoted.len() >= MAX_UNNOTED {
            self.unnoted.pop_front();
        }
        self.unnoted.push_back(upload);
    }
}

impl UnderWay {
    fn new(client: Client) -> Self {
        Self {
            client,
            noted: Arc::default(),
            fence: Arc::default(),
            #[cfg(test)]
            forgets: Arc::default(),
        }
    }

    /// `noted` is under way (again, for another attempt).
    async fn note(&self, noted: Noted) {
        self.note_all(vec![noted]).await;
    }

    /// Each of `noted` is under way, in one write. Past [`MAX_NOTED`], the oldest file
    /// waiting its turn makes room: an upload that started (or failed, to be tried
    /// again) is the one most worth naming, and is never dropped for another. With
    /// nothing waiting to drop, the new one is not noted. The one left out is counted
    /// either way: the next start tells how many were not sent, not only those named.
    async fn note_all(&self, noted: Vec<Noted>) {
        let mut notes = self.noted.lock().await;
        for noted in noted {
            notes.unnoted.retain(|other| *other != noted.upload);
            // Noted again (another attempt, or told again after a pause): in its place.
            if let Some(at) = notes
                .all
                .iter()
                .position(|other| other.upload == noted.upload)
            {
                notes.all[at] = noted;
                continue;
            }
            if notes.all.len() >= MAX_NOTED {
                match notes.all.iter().position(|other| other.waiting) {
                    Some(oldest) => {
                        let out = notes.all.remove(oldest);
                        notes.left_out(out.upload);
                    }
                    None => {
                        tracing::warn!("too many uploads under way: one is only counted");
                        notes.left_out(noted.upload);
                        continue;
                    }
                }
            }
            notes.all.push(noted);
        }
        self.write(&mut notes).await;
    }

    /// The message about the upload numbered `upload` is being handed to the send queue
    /// (`handed`), or did not get there.
    async fn handed(&self, upload: u64, handed: bool) {
        let mut notes = self.noted.lock().await;
        let mut all = notes.all.iter_mut();
        if let Some(noted) = all.find(|other| other.upload == upload && other.handed != handed) {
            noted.handed = handed;
            self.write(&mut notes).await;
        }
    }

    /// The upload numbered `upload` is no longer under way.
    async fn forget(&self, upload: u64) {
        self.forget_all(&[upload]).await;
    }

    /// The uploads numbered `uploads` are no longer under way, in one write.
    async fn forget_all(&self, uploads: &[u64]) {
        #[cfg(test)]
        self.forgets.fetch_add(1, Ordering::SeqCst);
        let mut notes = self.noted.lock().await;
        let before = (notes.all.len(), notes.unnoted.len());
        notes.all.retain(|other| !uploads.contains(&other.upload));
        notes.unnoted.retain(|other| !uploads.contains(other));
        if (notes.all.len(), notes.unnoted.len()) != before || notes.unwritten {
            self.write(&mut notes).await;
        }
    }

    /// Only the uploads numbered `uploads` are under way; the note is written whether
    /// or not that changed it.
    async fn keep(&self, uploads: &[u64]) {
        let mut notes = self.noted.lock().await;
        notes.all.retain(|other| uploads.contains(&other.upload));
        notes.unnoted.retain(|other| uploads.contains(other));
        self.write(&mut notes).await;
    }

    async fn write(&self, notes: &mut Notes) {
        // Until the store says it has them: a write stopped half-way leaves this set.
        notes.unwritten = true;
        // The page is frozen, or another has the session: the store is not this one's
        // to write. The notes stay as they are here, for the next write.
        if fenced(&self.fence) {
            return;
        }
        let store = self.client.state_store();
        let written = if notes.all.is_empty() && notes.unnoted.is_empty() {
            store.remove_custom_value(UNDER_WAY).await.map(drop)
        } else {
            store
                .set_custom_value(UNDER_WAY, encode(&notes.all, notes.unnoted.len()))
                .await
                .map(drop)
        };
        match written {
            Ok(()) => notes.unwritten = false,
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not note the big uploads under way");
            }
        }
    }
}

/// The notes of files that waited their turn behind a big upload
/// ([`BigUploadCmd::Waiting`]), once they go on as a send of files
/// (`MatrixCmd::SendFiles`): each is forgotten as its file reaches the send queue or is
/// refused, and those left once the send is answered (`upload::Uploads`), also where the
/// session ends first. The app is told of the send then; what it would say back reaches
/// a worker that has left the session. Before, it was the app's to say, and a session
/// that ended first kept the notes: files that went were told as not sent at the next
/// start.
#[derive(Clone)]
pub(super) struct SentNotes {
    under_way: UnderWay,
    /// The numbers not forgotten yet, by the place of their file in the send.
    left: Arc<std::sync::Mutex<Vec<Option<u64>>>>,
}

impl SentNotes {
    /// The file at `place` in the send went to the send queue, or was refused: its note
    /// goes. Taken off the list only once that is done, so that a send stopped meanwhile
    /// forgets it again; a write it cut short is then made whole (`Notes::unwritten`).
    pub(super) async fn forget(&self, place: usize) {
        let noted = lock_or_recover(&self.left).get(place).copied().flatten();
        let Some(upload) = noted else {
            return;
        };
        self.under_way.forget(upload).await;
        if let Some(left) = lock_or_recover(&self.left).get_mut(place) {
            *left = None;
        }
    }

    /// The send is answered, or stopped: the notes left go. With none left, a write cut
    /// short is still made whole (`Notes::unwritten`).
    pub(super) async fn forget_all(&self) {
        let left: Vec<u64> = lock_or_recover(&self.left)
            .iter()
            .flatten()
            .copied()
            .collect();
        self.under_way.forget_all(&left).await;
        for noted in lock_or_recover(&self.left).iter_mut() {
            if noted.is_some_and(|upload| left.contains(&upload)) {
                *noted = None;
            }
        }
    }

    /// No note is left to forget.
    pub(super) fn is_done(&self) -> bool {
        lock_or_recover(&self.left).iter().all(Option::is_none)
    }
}

/// The big uploads that were under way when this login's last page stopped (closed,
/// killed, or the session ended), and how many more were (past those noted), with those
/// an earlier start found and the app did not tell of yet. No longer noted as under
/// way: kept until the app has told of them ([`BigUploadCmd::Told`]). At the start of a
/// session, before any upload of its own begins.
pub async fn take_interrupted(client: &Client, fence: &AtomicBool) -> (Vec<Interrupted>, usize) {
    // Taken, they are moved: never by a page whose store is not its own to write.
    if fenced(fence) {
        return (Vec::new(), 0);
    }
    let (mut all, mut more) = read_note(client, UNTOLD).await;
    let (cut, cut_more) = read_note(client, UNDER_WAY).await;
    if !cut.is_empty() || cut_more > 0 {
        more = more.saturating_add(cut_more);
        for noted in cut {
            // Kept as untold already, by a start whose page closed before the note under
            // way was removed: told once.
            if all.contains(&noted) {
                continue;
            }
            if all.len() < MAX_NOTED {
                all.push(noted);
            } else {
                more = more.saturating_add(1);
            }
        }
        more = more.min(MAX_UNNOTED);
        let store = client.state_store();
        let kept = store.set_custom_value(UNTOLD, encode(&all, more)).await;
        if let Err(err) = &kept {
            tracing::warn!(why = %logsafe::kind(err), "could not keep the big uploads cut off");
        }
        // Kept until told: no longer noted as under way. Not kept, the note under way
        // stays, for the next start to find (told once more then, rather than never).
        if kept.is_ok()
            && let Err(err) = store.remove_custom_value(UNDER_WAY).await
        {
            tracing::warn!(why = %logsafe::kind(&err), "could not clear the big uploads under way");
        }
    }
    let interrupted = all
        .into_iter()
        .map(|noted| Interrupted {
            room_id: noted.room_id,
            name: noted_name(&noted.name),
            size: noted.size,
            waiting: noted.waiting,
            maybe_sent: noted.handed,
        })
        .collect();
    (interrupted, more)
}

/// The note under `key` in the store, as far as it is read: nothing if there is none,
/// or it cannot be read.
async fn read_note(client: &Client, key: &[u8]) -> (Vec<Noted>, usize) {
    match client.state_store().get_custom_value(key).await {
        Ok(Some(bytes)) => decode(&bytes),
        Ok(None) => (Vec::new(), 0),
        Err(err) => {
            tracing::warn!(why = %logsafe::kind(&err), "could not read the big uploads noted");
            (Vec::new(), 0)
        }
    }
}

/// Whether the worker's write fence is up, in the worker or for the whole page.
fn fenced(fence: &AtomicBool) -> bool {
    fence.load(Ordering::SeqCst) || super::is_browser_write_fenced_any()
}

/// How many uploads under way were not noted, as the note in the store says.
#[derive(serde::Serialize, serde::Deserialize)]
struct More {
    more: usize,
}

/// The note as it is stored: how many were left out (if any), then a line for each
/// upload (JSON, which holds no line break of its own), so that what fits of a note too
/// long to read whole can be read.
fn encode(all: &[Noted], more: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    if more > 0
        && let Ok(line) = serde_json::to_vec(&More { more })
    {
        bytes.extend(line);
        bytes.push(b'\n');
    }
    for noted in all {
        // Of plain fields, into memory: it does not fail.
        if let Ok(line) = serde_json::to_vec(noted) {
            bytes.extend(line);
            bytes.push(b'\n');
        }
    }
    bytes
}

/// What a note in the store holds, as far as it is read: whole lines of its first
/// [`MAX_NOTE_BYTES`], up to [`MAX_NOTED`] uploads, and how many more there were (said
/// so, past [`MAX_NOTED`], or past the bytes read: a line each). A line that is no note
/// is passed over. Before, a note past the bytes read gave nothing at all.
fn decode(bytes: &[u8]) -> (Vec<Noted>, usize) {
    let (read, rest) = bytes.split_at(bytes.len().min(MAX_NOTE_BYTES));
    let mut lines: Vec<&[u8]> = read.split(|byte| *byte == b'\n').collect();
    if !rest.is_empty() {
        // Cut within its last line: that one is counted with the rest.
        lines.pop();
    }
    let mut all = Vec::new();
    let mut more = rest.iter().filter(|byte| **byte == b'\n').count();
    for line in lines {
        if let Ok(noted) = serde_json::from_slice::<Noted>(line) {
            if all.len() < MAX_NOTED {
                all.push(noted);
            } else {
                more = more.saturating_add(1);
            }
        } else if let Ok(More { more: left_out }) = serde_json::from_slice(line) {
            more = more.saturating_add(left_out);
        }
    }
    (all, more.min(MAX_UNNOTED))
}

/// A [`BigUploadCmd::Start`], taken apart.
pub struct Started {
    pub upload: u64,
    pub attempt: u32,
    pub file: PickedFile,
    pub caption: Option<Outgoing>,
    /// The thread it goes to, if it is not the room itself.
    pub thread: Option<String>,
    pub reply_to: Option<String>,
    pub metadata: Metadata,
}

/// Uploads the file and hands the message about it to the send queue, in the lane of its room;
/// or why not. What became of the message in the lane has been told by then, and is the answer.
async fn send(
    client: &Client,
    timeline: &Arc<Timeline>,
    command: Started,
    tell: &impl Fn(BigUploadState),
    (control, rest): (&Arc<Control>, Rest),
    (door, lanes, events, under_way): (&Door, &Lanes, &crate::matrix::MatrixEventTx, &UnderWay),
) -> Result<Option<BigUploadState>, String> {
    let room = timeline.room();
    if room.state() != matrix_sdk::RoomState::Joined {
        return Err("you are not in this room".to_owned());
    }
    // (Asked of a room that was joined just now. The file stays, to be sent again.)
    let encrypted = on_server::encrypted(room)
        .await
        .ok_or("the room could not be asked whether it is encrypted")?;
    if encrypted {
        tell(BigUploadState::Encrypting);
    }
    let mut io = PlatformIo::new(&command.file)?;
    let gathered = gather(&mut io, &command.file, command.metadata, encrypted).await?;
    let content_type = match gathered.keys {
        Some(_) => ENCRYPTED_TYPE,
        None => gathered.big.mime.as_str(),
    };
    let mut shown = None;
    let progress = |sent: u64, total: u64| {
        // A whole percent at a time: the app redraws for each.
        let percent = sent.min(total).saturating_mul(100).checked_div(total);
        if shown != Some(percent) {
            shown = Some(percent);
            tell(BigUploadState::Uploading { sent, total });
        }
    };
    let uri = upload_renewing(&mut io, client, door, content_type, progress).await?;
    drop(io);
    let source = match gathered.keys {
        Some(keys) => MediaSource::Encrypted(Box::new(EncryptedFile::new(
            uri,
            keys.encryption_info,
            keys.hashes,
        ))),
        None => MediaSource::Plain(uri),
    };
    let small_version = gathered
        .big
        .picture
        .as_ref()
        .and_then(|p| p.thumbnail.as_ref())
        .or_else(|| {
            gathered
                .big
                .video
                .as_ref()
                .and_then(|v| v.thumbnail.as_ref())
        });
    let poster = match small_version {
        Some(small) => {
            door.opens().await;
            poster(client, encrypted, small).await
        }
        None => None,
    };
    let (caption, mentions) = command
        .caption
        .map(super::upload::caption_content)
        .unwrap_or((None, None));
    let mut content = RoomMessageEventContentWithoutRelation::new(message_type(
        &gathered.big,
        gathered.size,
        source,
        caption,
        poster,
    ));
    if let Some(mentions) = mentions {
        content = content.add_mentions(mentions);
    }
    let (upload, attempt) = (command.upload, command.attempt);
    let (queued, was_queued) = oneshot::channel();
    let piece = {
        let (timeline, control) = (Arc::clone(timeline), Arc::clone(control));
        let under_way = under_way.clone();
        let (thread, reply_to) = (command.thread.clone(), command.reply_to);
        move |mut turn: Turn, mut answer: Answer| async move {
            let content = placed(&timeline, thread.as_deref(), content, reply_to.as_deref());
            let content = match turn.load("the message you answer", content).await {
                Some(Ok(content)) => content,
                Some(Err(err)) => {
                    let _ = queued.send(Err(format!("{err:#}")));
                    return;
                }
                None => return,
            };
            let queue = async {
                // From here it goes: a cancel that comes now is answered once it is in the
                // queue.
                if !control.begin_queueing() {
                    return Err("cancelled".to_owned());
                }
                // First, as the page may be closed or killed in the middle of it.
                under_way.handed(upload, true).await;
                let queued = timeline.send(content.into()).await;
                queued.map(drop).map_err(|err| {
                    tracing::warn!(why = %logsafe::kind(&err), "could not queue the message about a big file");
                    NOT_QUEUED.to_owned()
                })
            };
            if let Some(outcome) = turn.write(timeline.room(), &mut answer, queue).await {
                // Told here: the upload's own task is gone where the worker has crashed meanwhile.
                let state = control.end(outcome);
                match state.clone() {
                    Some(state) => answer.give(update(upload, attempt, state)),
                    None => answer.done(),
                }
                let _ = queued.send(Ok(state));
            }
        }
    };
    let unsure = move || update(upload, attempt, BigUploadState::Unsure);
    let answer = Answer::elsewhere_or(events.clone(), unsure);
    lanes.push(room.room_id(), command.thread, rest, answer, piece);
    match was_queued.await {
        Ok(ended) => ended,
        Err(_) if control.unsure() => Ok(None),
        // The session stopped before its turn came, or the room was left.
        Err(_) => Err(NOT_QUEUED.to_owned()),
    }
}

/// Why a file that was uploaded was not sent all the same.
const NOT_QUEUED: &str = "the message about it could not be queued";

/// Uploads what `io` gathered; a session the server does not accept is renewed once
/// (where it can be: `refresh_access_token`) and the upload tried again.
async fn upload_renewing<I: Io>(
    io: &mut I,
    client: &Client,
    door: &Door,
    content_type: &str,
    mut progress: impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, String> {
    door.opens().await;
    match io.upload(client, content_type, &mut progress).await {
        Ok(uri) => return Ok(uri),
        Err(UploadError::Failed(why)) => return Err(why),
        Err(UploadError::Unauthorized) => {}
    }
    // (A page that has lost its place could not save the new tokens, and the old ones would be
    // used up.)
    door.opens().await;
    if let Err(err) = client.refresh_access_token().await {
        tracing::warn!(why = %logsafe::kind(&err), "could not renew the session for a big upload");
        return Err(SESSION_REFUSED.to_owned());
    }
    door.opens().await;
    match io.upload(client, content_type, &mut progress).await {
        Ok(uri) => Ok(uri),
        Err(UploadError::Failed(why)) => Err(why),
        Err(UploadError::Unauthorized) => Err(SESSION_REFUSED.to_owned()),
    }
}

/// Uploads a video's poster, the SDK's way (it is small), encrypted in an encrypted
/// room. `None` if it cannot be: the video goes without one.
async fn poster(
    client: &Client,
    encrypted: bool,
    small: &Thumbnail,
) -> Option<(MediaSource, Box<ThumbnailInfo>)> {
    let mime: mime::Mime = small.mime.parse().ok()?;
    let source = if encrypted {
        let mut reader = std::io::Cursor::new(&small.bytes);
        match client.upload_encrypted_file(&mut reader).await {
            Ok(file) => MediaSource::Encrypted(Box::new(file)),
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a video's poster");
                return None;
            }
        }
    } else {
        match client
            .media()
            .upload(&mime, small.bytes.clone(), None)
            .await
        {
            Ok(answer) => MediaSource::Plain(answer.content_uri),
            Err(err) => {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a video's poster");
                return None;
            }
        }
    };
    let mut info = ThumbnailInfo::new();
    info.width = Some(small.width.into());
    info.height = Some(small.height.into());
    info.mimetype = Some(small.mime.to_owned());
    info.size = UInt::new(small.bytes.len() as u64);
    Some((source, Box::new(info)))
}

/// The message about a big or spilled file of `size` bytes found at `source`, as the SDK
/// makes one for a file it sends (`make_media_type` in matrix-sdk 0.21.0, after MSC2530):
/// with a caption, the caption is its body and the name its file name; without, the name
/// is its body. Spilled pictures up to [`crate::files::BIG_FILE`] go out as `m.image`
/// (with dimensions and thumbnail when parsed, or without dimensions for formats such as
/// HEIC); pictures strictly larger than `BIG_FILE` go as `m.file` so clients do not auto-
/// decode them inline.
fn message_type(
    big: &BigFile,
    size: u64,
    source: MediaSource,
    caption: Option<TextMessageEventContent>,
    poster: Option<(MediaSource, Box<ThumbnailInfo>)>,
) -> MessageType {
    let (body, formatted, filename) = match caption {
        Some(TextMessageEventContent {
            body, formatted, ..
        }) => (body, formatted, Some(big.name.clone())),
        None => (big.name.clone(), None, None),
    };
    let size = UInt::new(size);
    let mimetype = Some(big.mime.clone());
    if big.is_image {
        let (thumbnail_source, thumbnail_info) = poster.unzip();
        let mut info = ImageInfo::new();
        info.mimetype = mimetype;
        info.size = size;
        if let Some(picture) = &big.picture {
            info.width = Some(picture.width.into());
            info.height = Some(picture.height.into());
            info.blurhash = super::upload::blurhash_text(&picture.blurhash);
        }
        info.thumbnail_source = thumbnail_source;
        info.thumbnail_info = thumbnail_info;
        let mut content = ImageMessageEventContent::new(body, source);
        content.info = Some(Box::new(info));
        content.formatted = formatted;
        content.filename = filename;
        return MessageType::Image(content);
    }
    match big.mime.split('/').next() {
        Some("video") => {
            let (thumbnail_source, thumbnail_info) = poster.unzip();
            let mut info = VideoInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            if let Some(video) = &big.video {
                info.width = Some(video.width.into());
                info.height = Some(video.height.into());
                info.duration = video.duration;
                info.blurhash = super::upload::blurhash_text(&video.blurhash);
            }
            info.thumbnail_source = thumbnail_source;
            info.thumbnail_info = thumbnail_info;
            let mut content = VideoMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::Video(content)
        }
        Some("audio") => {
            let mut info = AudioInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            let mut content = AudioMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::Audio(content)
        }
        Some(_) | None => {
            let mut info = FileInfo::new();
            info.mimetype = mimetype;
            info.size = size;
            let mut content = FileMessageEventContent::new(body, source);
            content.info = Some(Box::new(info));
            content.formatted = formatted;
            content.filename = filename;
            MessageType::File(content)
        }
    }
}

// ----- the slices ------------------------------------------------------------------

/// What a big upload needs of the place it runs: the file, read slice by slice; a
/// place outside the app's memory where what goes out is gathered, in order; and the
/// upload of that.
trait Io {
    /// `len` bytes of the file from `at`, into `into` (in place of what it held): all of
    /// them, or why not.
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String>;
    /// Adds `bytes` to what goes out.
    fn keep(&mut self, bytes: &[u8]) -> Result<(), String>;
    /// Adds the file from `at` to its end, as it is, to what goes out (an unencrypted
    /// room: nothing of it is read).
    fn keep_rest(&mut self, at: u64) -> Result<(), String>;
    /// Uploads what was gathered, as `content_type`; `progress` is told the bytes sent
    /// so far and in all as they go.
    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError>;
}

/// Why an upload did not work.
#[derive(Debug, PartialEq, Eq)]
enum UploadError {
    /// The server did not take the session's token (401): a renewed one may do. Only
    /// the browser's own upload sees one: natively the SDK uploads, and renews itself.
    #[cfg_attr(
        not(any(target_family = "wasm", test)),
        expect(dead_code, reason = "only the browser's upload reads a 401")
    )]
    Unauthorized,
    /// Anything else: why, in a few words for the user.
    Failed(String),
}

#[cfg(target_family = "wasm")]
type PlatformIo = browser::BrowserIo;
#[cfg(not(target_family = "wasm"))]
type PlatformIo = MemoryIo;

/// What was gathered of a big file, ready to go.
struct Gathered {
    big: BigFile,
    /// The file's size, a picture's once it is cleaned: what goes out is as long (AES-CTR
    /// adds nothing).
    size: u64,
    /// The key and the hash of what goes out, in an encrypted room.
    keys: Option<MediaEncryptionInfo>,
}

/// Reads the file in slices and gathers what goes out: in an encrypted room each slice
/// encrypted as it comes; in another the file as it is (its first slice rewritten when
/// it is a QuickTime video that goes as an MP4). What its message says is found on the
/// way: the type from the first slice, a video's size and length from its boxes.
///
/// With [`Metadata::Remove`] a picture is read whole, once and into one buffer, and
/// cleaned there before anything is made of it or gathered: it takes no more memory than a
/// picture that did not wait as a picked file, as one larger than
/// [`crate::files::BIG_FILE`] is refused, like one that cannot be cleaned.
async fn gather<I: Io>(
    io: &mut I,
    file: &PickedFile,
    metadata: Metadata,
    encrypted: bool,
) -> Result<Gathered, String> {
    let mut size = file.size();
    let name = upload::bytes_name(file.name());
    let unreadable = format!("{name} could not be read (was it changed or moved?)");
    let mut slice = Vec::with_capacity(SLICE.min(usize::try_from(size).unwrap_or(SLICE)));
    io.read(0, slice_len(0, size), &mut slice)
        .await
        .map_err(|_| unreadable.clone())?;
    let what = match metadata {
        Metadata::Keep => What::Other,
        Metadata::Remove => picture_metadata::what(&name, Some(file.mime()), &slice),
    };
    let cleaned = match what {
        What::Other => false,
        What::Uncleanable => return Err(upload::picture_stays(upload::METADATA_STAYS)),
        What::Cleanable(_) if size > crate::files::BIG_FILE => {
            return Err(upload::picture_stays(&upload::too_large_to_clean()));
        }
        What::Cleanable(_) => {
            slice.reserve_exact(
                usize::try_from(size)
                    .unwrap_or(0)
                    .saturating_sub(slice.len()),
            );
            let mut next = Vec::new();
            while (slice.len() as u64) < size {
                let at = slice.len() as u64;
                io.read(at, slice_len(at, size), &mut next)
                    .await
                    .map_err(|_| unreadable.clone())?;
                slice.extend_from_slice(&next);
            }
            slice = picture_metadata::clean(&name, Some(file.mime()), slice).map_err(
                |picture_metadata::CannotClean| upload::picture_stays(upload::METADATA_STAYS),
            )?;
            size = slice.len() as u64;
            true
        }
    };
    let mime = upload::big_file_type(&name, file.mime(), &slice);
    let movie = if mime.starts_with("video/") {
        read_movie(io, &slice, size).await
    } else {
        None
    };
    let big = upload::big_file(
        name,
        mime,
        size,
        &mut slice,
        movie,
        file.video(),
        file.small(),
    );
    if !encrypted {
        if cleaned {
            io.keep(&slice)?;
        } else if big.rewritten {
            io.keep(&slice)?;
            io.keep_rest(slice.len() as u64)?;
        } else {
            io.keep_rest(0)?;
        }
        return Ok(Gathered {
            big,
            size,
            keys: None,
        });
    }
    let mut encryptor = SliceEncryptor::new();
    let mut at = 0;
    loop {
        // One slice, or all of a cleaned picture: a slice of it at a time then.
        for part in slice.chunks_mut(SLICE) {
            encryptor.encrypt(part).map_err(|_| unreadable.clone())?;
            io.keep(part)?;
        }
        at += slice.len() as u64;
        if at >= size {
            break;
        }
        io.read(at, slice_len(at, size), &mut slice)
            .await
            .map_err(|_| unreadable.clone())?;
    }
    Ok(Gathered {
        big,
        size,
        keys: Some(encryptor.finish()),
    })
}

/// How long the slice from `at` of a file of `size` bytes is.
fn slice_len(at: u64, size: u64) -> usize {
    usize::try_from(size.saturating_sub(at)).map_or(SLICE, |rest| rest.min(SLICE))
}

/// A video's boxes, read from the file a few bytes at a time as [`Movie::read_from`]
/// reads them from a disk: its `ftyp` (which comes first, in `head`), then box after
/// box until `moov`, which is read whole unless it is larger than [`MAX_MOOV`]. `None`
/// as there.
async fn read_movie<I: Io>(io: &mut I, head: &[u8], size: u64) -> Option<Movie> {
    let (kind, header, length) = movie::header(head, size)?;
    if kind != *b"ftyp" || length > movie::MAX_FTYP {
        return None;
    }
    let ftyp = head.get(usize::try_from(header).ok()?..usize::try_from(length).ok()?)?;
    let mut at = length;
    let mut buffer = Vec::new();
    for _ in 0..movie::MAX_BOXES {
        let rest = size.checked_sub(at)?;
        io.read(at, usize::try_from(rest.min(16)).ok()?, &mut buffer)
            .await
            .ok()?;
        let (kind, header, length) = movie::header(&buffer, rest)?;
        if kind == *b"moov" {
            let body = length - header;
            if body > MAX_MOOV {
                return None;
            }
            io.read(at + header, usize::try_from(body).ok()?, &mut buffer)
                .await
                .ok()?;
            return Movie::from_boxes(ftyp, &buffer);
        }
        at += length;
    }
    None
}

/// AES-CTR over a file's slices, one after another, with the SHA-256 of what comes
/// out: the SDK's [`AttachmentEncryptor`], which encrypts what it reads from a reader.
/// A slice is already where it goes; the reader ([`InPlace`]) only says so, and the
/// encryptor encrypts it there: no copy is made, and nothing waits for a reader.
struct SliceEncryptor(AttachmentEncryptor<'static, InPlace>);

/// A reader that has read what its buffer holds already: all of it.
struct InPlace;

impl Read for InPlace {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
}

impl SliceEncryptor {
    fn new() -> Self {
        // The encryptor borrows its reader for as long as it lives. This one holds
        // nothing: a box of it takes no memory, and is leaked for nothing.
        Self(AttachmentEncryptor::new(Box::leak(Box::new(InPlace))))
    }

    /// Encrypts `slice` in place: the next part of the file.
    fn encrypt(&mut self, slice: &mut [u8]) -> std::io::Result<()> {
        self.0.read_exact(slice)
    }

    /// The key, and the hash of all that came out.
    fn finish(self) -> MediaEncryptionInfo {
        self.0.finish()
    }
}

/// Natively a big file's bytes are in memory (only tests make one), and the SDK uploads
/// them: what the browser does with its own file, its `Blob` and XMLHttpRequest
/// (`browser::BrowserIo`), done the plain way.
#[cfg(not(target_family = "wasm"))]
struct MemoryIo {
    file: Arc<[u8]>,
    out: Vec<u8>,
}

#[cfg(not(target_family = "wasm"))]
impl MemoryIo {
    fn new(file: &PickedFile) -> Result<Self, String> {
        Ok(Self {
            file: Arc::clone(file.bytes()),
            out: Vec::new(),
        })
    }
}

#[cfg(not(target_family = "wasm"))]
impl Io for MemoryIo {
    async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
        let at = usize::try_from(at).map_err(|_| "past its end".to_owned())?;
        let bytes = at
            .checked_add(len)
            .and_then(|end| self.file.get(at..end))
            .ok_or_else(|| "past its end".to_owned())?;
        into.clear();
        into.extend_from_slice(bytes);
        Ok(())
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn keep_rest(&mut self, at: u64) -> Result<(), String> {
        let rest = usize::try_from(at)
            .ok()
            .and_then(|at| self.file.get(at..))
            .ok_or_else(|| "past its end".to_owned())?;
        self.out.extend_from_slice(rest);
        Ok(())
    }

    async fn upload(
        &mut self,
        client: &Client,
        content_type: &str,
        mut progress: impl FnMut(u64, u64),
    ) -> Result<OwnedMxcUri, UploadError> {
        let mime: mime::Mime = content_type
            .parse()
            .map_err(|_| UploadError::Failed("its type cannot be sent".to_owned()))?;
        let total = self.out.len() as u64;
        progress(0, total);
        // The SDK renews the session itself here.
        let answer = client
            .media()
            .upload(&mime, self.out.clone(), None)
            .await
            .map_err(|err| {
                tracing::warn!(why = %logsafe::kind(&err), "could not upload a big file");
                UploadError::Failed(super::upload::failure_reason(&err))
            })?;
        progress(total, total);
        Ok(answer.content_uri)
    }
}

// ----- the server's answer (the browser's own upload) ------------------------------

/// The address to upload to on `homeserver`: its media API's upload, under whatever
/// path the server's address has.
#[cfg(any(target_family = "wasm", test))]
fn upload_url(homeserver: &url::Url) -> Option<url::Url> {
    let mut url = homeserver.clone();
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .extend(["_matrix", "media", "v3", "upload"]);
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

/// What the server's answer to an upload (its `status` and its `text`) says: where the
/// file now is, or why not. The server's words are made safe and short.
#[cfg(any(target_family = "wasm", test))]
fn answer(status: u16, text: &str) -> Result<OwnedMxcUri, UploadError> {
    #[derive(serde::Deserialize)]
    struct Uploaded {
        content_uri: String,
    }
    #[derive(serde::Deserialize, Default)]
    #[serde(default)]
    struct Refused {
        errcode: String,
        error: String,
    }
    let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
    // An answer too long to read (a proxy's error page, say) is taken as no text: its
    // status still counts, and a 2xx without an address is not understood.
    let text = if text.len() > MAX_ANSWER { "" } else { text };
    let refused = || serde_json::from_str::<Refused>(text).unwrap_or_default();
    match status {
        200..=299 => match serde_json::from_str::<Uploaded>(text) {
            Ok(Uploaded { content_uri }) => {
                let uri = OwnedMxcUri::from(content_uri);
                if uri.is_valid() {
                    Ok(uri)
                } else {
                    failed("the server's answer was not understood")
                }
            }
            Err(_) => failed("the server's answer was not understood"),
        },
        // No answer at all: the network, or the browser (a page going away).
        0 => failed("the server could not be reached"),
        401 => Err(UploadError::Unauthorized),
        413 => failed("too large for the server"),
        403 => failed("the server did not allow it"),
        429 => failed("the server asks to slow down"),
        _ if refused().errcode == "M_TOO_LARGE" => failed("too large for the server"),
        _ => {
            let Refused { errcode, error } = refused();
            let said = match (errcode.is_empty(), error.is_empty()) {
                (true, true) => format!("the server said: {status}"),
                (false, true) => format!("the server said: {status} {errcode}"),
                (true, false) => format!("the server said: {status}: {error}"),
                (false, false) => format!("the server said: {status} {errcode}: {error}"),
            };
            Err(UploadError::Failed(truncate(
                sanitize_line(&said).trim(),
                120,
            )))
        }
    }
}

/// The end of the browser's upload: what the server's answer says, with the bar at
/// 100% only for a file the server took. The answer's text, `length` long (`None`: no
/// text came), is copied into the app's memory by `read` only when it is short; a
/// longer one is taken as no text (see [`answer`]).
#[cfg(any(target_family = "wasm", test))]
fn upload_answered(
    status: u16,
    length: Option<usize>,
    read: impl FnOnce() -> String,
    total: u64,
    progress: &mut impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, UploadError> {
    let text = match length {
        Some(length) if length <= MAX_ANSWER => read(),
        Some(_) | None => String::new(),
    };
    let result = answer(status, &text);
    if result.is_ok() {
        progress(total, total);
    }
    result
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use futures::executor::block_on;
    use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;
    use matrix_sdk_base::crypto::AttachmentDecryptor;

    use super::*;
    use crate::movie::tests::{bx, iphone_mov};

    /// A big file's bytes in memory, read and gathered as the browser does it, with
    /// what it was asked.
    #[derive(Default)]
    struct FakeIo {
        file: Vec<u8>,
        out: Vec<u8>,
        /// The slices read: where and how long.
        reads: Vec<(u64, usize)>,
        /// The parts kept: their lengths (`None` for the rest of the file).
        parts: Vec<Option<usize>>,
        /// Answers to give to uploads, in turn.
        answers: Vec<Result<OwnedMxcUri, UploadError>>,
        /// The uploads asked for: their type and length.
        uploads: Vec<(String, usize)>,
        /// The session's token at each upload.
        tokens: Vec<Option<String>>,
    }

    impl FakeIo {
        fn of(file: &[u8]) -> Self {
            Self {
                file: file.to_vec(),
                ..Self::default()
            }
        }
    }

    impl Io for FakeIo {
        async fn read(&mut self, at: u64, len: usize, into: &mut Vec<u8>) -> Result<(), String> {
            self.reads.push((at, len));
            let at = at as usize;
            let bytes = self.file.get(at..at + len).ok_or("past its end")?;
            into.clear();
            into.extend_from_slice(bytes);
            Ok(())
        }

        fn keep(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.parts.push(Some(bytes.len()));
            self.out.extend_from_slice(bytes);
            Ok(())
        }

        fn keep_rest(&mut self, at: u64) -> Result<(), String> {
            self.parts.push(None);
            let rest = self.file[at as usize..].to_vec();
            self.out.extend_from_slice(&rest);
            Ok(())
        }

        async fn upload(
            &mut self,
            client: &Client,
            content_type: &str,
            mut progress: impl FnMut(u64, u64),
        ) -> Result<OwnedMxcUri, UploadError> {
            self.uploads.push((content_type.to_owned(), self.out.len()));
            self.tokens.push(client.access_token());
            let total = self.out.len() as u64;
            progress(total / 2, total);
            progress(total, total);
            self.answers.remove(0)
        }
    }

    /// Bytes that are no particular file.
    fn noise(len: usize) -> Vec<u8> {
        (0..len).map(|n| (n * 7919 % 251) as u8).collect()
    }

    fn picked(name: &str, mime: &str, bytes: &[u8]) -> PickedFile {
        PickedFile::from_bytes(name, mime, bytes.to_vec())
    }

    fn copy(keys: &MediaEncryptionInfo) -> MediaEncryptionInfo {
        MediaEncryptionInfo {
            encryption_info: keys.encryption_info.clone(),
            hashes: keys.hashes.clone(),
        }
    }

    /// Decrypts what went out with what the message says of it, as anyone's app does:
    /// the SDK's decryptor, which checks the hash over all of it at the end.
    fn decrypted(out: &[u8], keys: MediaEncryptionInfo) -> Vec<u8> {
        let mut input = Cursor::new(out);
        let mut reader = AttachmentDecryptor::new(&mut input, keys).unwrap();
        let mut plain = Vec::new();
        reader.read_to_end(&mut plain).unwrap();
        plain
    }

    /// An iPhone's QuickTime video with `media` bytes of video data: `ftyp`, `wide`,
    /// `mdat`, then `moov` at the end, as the camera writes it.
    fn big_mov(media: usize) -> Vec<u8> {
        let small = iphone_mov(b"hvc1", true);
        // `ftyp` (20 bytes), `wide` (8), `mdat` (72), then `moov`.
        let mut file = small[..28].to_vec();
        file.extend_from_slice(&bx(b"mdat", &noise(media)));
        file.extend_from_slice(&small[100..]);
        assert_eq!(&small[104..108], b"moov");
        file
    }

    /// Encrypted slice by slice, the file decrypts back whole and its hash is right,
    /// whatever the length of the file (the counter runs on across the slices); each
    /// byte is read once, a slice at a time.
    #[test]
    fn a_file_encrypted_in_slices_decrypts_back_whole() {
        for len in [
            0,
            1,
            15,
            16,
            17,
            SLICE - 1,
            SLICE,
            SLICE + 1,
            2 * SLICE + 12_345,
        ] {
            let file = noise(len);
            let mut io = FakeIo::of(&file);
            let gathered = block_on(gather(
                &mut io,
                &picked("data.bin", "", &file),
                Metadata::Keep,
                true,
            ))
            .unwrap();
            assert_eq!(io.out.len(), len, "{len}");
            // The key is random, so n encrypted bytes equal the plain ones by chance once in
            // 256^n: for one byte in 256 runs. Only from a whole AES block on (odds 2^-128)
            // does a match say the file went out as it is.
            if len >= 16 {
                assert_ne!(io.out, file, "{len}: not encrypted");
            }
            assert_eq!(gathered.size, len as u64);
            assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), file, "{len}");
            assert!(io.reads.iter().all(|(_, read)| *read <= SLICE), "{len}");
            assert_eq!(io.reads.iter().map(|(_, read)| read).sum::<usize>(), len);
            assert!(io.parts.iter().all(|part| part.is_some_and(|n| n <= SLICE)));
        }
    }

    #[test]
    fn gather_preserves_picture_dimensions_and_small_thumbnail_for_spilled_photos() {
        let full = crate::upload::tests::png(1600, 1200);
        let thumb_bytes = crate::upload::tests::png(320, 240);
        let small = crate::files::BrowserThumbnail {
            bytes: thumb_bytes.into(),
            mime: "image/png",
            width: 320,
            height: 240,
            blurhash: crate::images::BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
        };
        let file = PickedFile::from_bytes("photo.png", "image/png", full.clone()).with_small(small);
        let mut io = FakeIo::of(&full);
        let gathered = block_on(gather(&mut io, &file, Metadata::Keep, false)).unwrap();
        let pic = gathered
            .big
            .picture
            .expect("spilled <= BIG_FILE photo keeps picture metadata");
        assert_eq!((pic.width, pic.height), (1600, 1200));
        assert_eq!(
            pic.thumbnail.as_ref().map(|t| (t.width, t.height, t.mime)),
            Some((320, 240, "image/png"))
        );
        assert!(pic.blurhash.is_some());
    }

    #[test]
    fn message_type_sends_unparseable_spilled_heic_under_big_file_as_image_without_dimensions() {
        let mut heic_head = b"\x00\x00\x00\x18ftypheic\x00\x00\x00\x00mif1heic".to_vec();
        let mime = crate::upload::big_file_type("IMG_0001.heic", "image/heic", &heic_head);
        let size = 6 * 1000 * 1000;
        let big = crate::upload::big_file(
            "IMG_0001.heic".to_owned(),
            mime,
            size,
            &mut heic_head,
            None,
            None,
            None,
        );
        let source = MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/heic"));
        match message_type(&big, size, source, None, None) {
            MessageType::Image(img) => {
                let info = img.info.as_deref().expect("image info present");
                assert_eq!(info.mimetype.as_deref(), Some("image/heic"));
                assert_eq!(info.size, UInt::new(size));
                assert_eq!(info.width, None);
                assert_eq!(info.height, None);
            }
            other => {
                panic!("expected MessageType::Image for spilled <= BIG_FILE HEIC, got {other:?}")
            }
        }
    }

    /// What goes out is what the SDK's encryption makes of the file in one go with the
    /// same key: the slices change nothing of it. (AES-CTR is its own inverse, so the
    /// SDK's decryptor run over the plain file, short of its end where it would check
    /// the hash, encrypts it.) A changed slice no longer decrypts.
    #[test]
    fn slices_encrypt_as_the_sdk_does_in_one_go() {
        let file = noise(3 * SLICE + 99);
        let mut io = FakeIo::of(&file);
        let keys = block_on(gather(
            &mut io,
            &picked("x", "", &file),
            Metadata::Keep,
            true,
        ))
        .unwrap()
        .keys
        .unwrap();
        let mut plain = Cursor::new(file.clone());
        let mut one_go = AttachmentDecryptor::new(&mut plain, copy(&keys)).unwrap();
        let mut whole = vec![0; file.len()];
        one_go.read_exact(&mut whole).unwrap();
        assert_eq!(whole, io.out);
        // The hash covers every slice.
        let mut tampered = io.out.clone();
        tampered[SLICE + 5] ^= 1;
        let mut input = Cursor::new(tampered);
        let mut reader = AttachmentDecryptor::new(&mut input, keys).unwrap();
        assert!(reader.read_to_end(&mut Vec::new()).is_err());
    }

    /// In a room that is not encrypted nothing of the file is read but its first
    /// slice (for its type): the file goes as it is.
    #[test]
    fn an_unencrypted_room_gets_the_file_as_it_is() {
        let file = noise(2 * SLICE + 7);
        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(
            &mut io,
            &picked("data.bin", "", &file),
            Metadata::Keep,
            false,
        ))
        .unwrap();
        assert!(gathered.keys.is_none());
        assert_eq!(io.reads, [(0, SLICE)]);
        assert_eq!(io.parts, [None]);
        assert_eq!(io.out, file);
        assert_eq!(gathered.big.mime, "application/octet-stream");
        assert_eq!(gathered.big.name, "data.bin");
    }

    /// With the setting on a picture that waited as a picked file goes without its metadata,
    /// encrypted or not: read once, a slice at a time, and what is said of it is of the
    /// clean file. Nothing of the original is kept to go out.
    #[test]
    fn a_picked_picture_goes_without_its_metadata() {
        use crate::picture_metadata::tests::{full, tells};

        // Longer than a slice when it is clean, too.
        let mut large = Vec::new();
        image::RgbImage::from_pixel(1000, 900, image::Rgb([9, 90, 200]))
            .write_to(&mut Cursor::new(&mut large), image::ImageFormat::Bmp)
            .unwrap();
        large.extend_from_slice(b"SECRET tail");
        for (name, file, shown) in [
            ("photo.jpg", full(image::ImageFormat::Jpeg, 6), None),
            // A name and a type that say otherwise change nothing.
            ("IMG_1.heic", full(image::ImageFormat::Jpeg, 6), None),
            ("large.bmp", large, Some((1000, 900))),
        ] {
            assert!(tells(&file));
            let clean = picture_metadata::clean(name, None, file.clone()).unwrap();
            let given = picked(name, "application/octet-stream", &file);

            let mut io = FakeIo::of(&file);
            let gathered = block_on(gather(&mut io, &given, Metadata::Remove, false)).unwrap();
            assert_eq!(io.out, clean, "{name}");
            assert!(!tells(&io.out));
            assert_eq!(gathered.size, clean.len() as u64);
            assert!(gathered.big.is_image);
            assert_ne!(gathered.big.mime, "application/octet-stream");
            let picture = gathered.big.picture.as_ref().unwrap();
            if let Some(shown) = shown {
                assert_eq!((picture.width, picture.height), shown);
            }
            assert!(io.reads.iter().all(|(_, read)| *read <= SLICE), "{name}");
            assert_eq!(
                io.reads.iter().map(|(_, read)| read).sum::<usize>(),
                file.len()
            );

            let mut io = FakeIo::of(&file);
            let gathered = block_on(gather(&mut io, &given, Metadata::Remove, true)).unwrap();
            assert_eq!(gathered.size, clean.len() as u64);
            assert_eq!(io.out.len(), clean.len());
            assert!(io.parts.iter().all(|part| part.is_some_and(|n| n <= SLICE)));
            assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), clean, "{name}");

            // The setting off: to the byte.
            let mut io = FakeIo::of(&file);
            let gathered = block_on(gather(&mut io, &given, Metadata::Keep, false)).unwrap();
            assert_eq!(io.out, file, "{name}");
            assert_eq!(gathered.size, file.len() as u64);
        }
    }

    /// With the setting on a picked picture that cannot be cleaned does not go, nor one the
    /// browser never holds whole: nothing is kept to go out. Any other file goes as it is.
    #[test]
    fn a_picked_picture_that_cannot_be_cleaned_does_not_go() {
        for encrypted in [true, false] {
            for (name, mime, file) in crate::upload::tests::uncleanable() {
                let mut io = FakeIo::of(&file);
                let given = picked(name, mime, &file);
                let refused = block_on(gather(&mut io, &given, Metadata::Remove, encrypted));
                let why = upload::picture_stays(upload::METADATA_STAYS);
                assert_eq!(refused.err(), Some(why), "{name}");
                assert!(io.parts.is_empty(), "{name}");
            }
            // Larger than what is held whole: refused after its first slice.
            let mut huge = crate::picture_metadata::tests::full(image::ImageFormat::Jpeg, 6);
            huge.resize(usize::try_from(crate::files::BIG_FILE).unwrap() + 1, 0);
            let mut io = FakeIo::of(&huge);
            let given = picked("huge.jpg", "image/jpeg", &huge);
            let refused = block_on(gather(&mut io, &given, Metadata::Remove, encrypted));
            let why = upload::picture_stays(&upload::too_large_to_clean());
            assert_eq!(refused.err(), Some(why));
            assert_eq!(io.reads, [(0, SLICE)]);
            assert!(io.parts.is_empty());

            let file = big_mov(SLICE);
            let given = picked("clip.mov", "video/quicktime", &file);
            let sent = |metadata| {
                let mut io = FakeIo::of(&file);
                let gathered = block_on(gather(&mut io, &given, metadata, false)).unwrap();
                (io.out, gathered.size, gathered.big.mime)
            };
            assert!(sent(Metadata::Remove) == sent(Metadata::Keep));
        }
    }

    /// An iPhone's QuickTime video goes as an MP4: its brand rewritten in its first
    /// slice (and nowhere else), its name `.mp4`, its size from its `moov` box at the
    /// end, read a box header at a time and then whole; encrypted or not.
    #[test]
    fn a_big_quicktime_video_goes_as_an_mp4_rewritten_in_its_first_slice() {
        let file = big_mov(2 * SLICE + SLICE / 2);
        let mut expected = file.clone();
        assert!(movie::quicktime_to_mp4(&mut expected));
        let given = picked("IMG_0042.MOV", "video/quicktime", &file);

        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Keep, true)).unwrap();
        assert_eq!(gathered.big.name, "IMG_0042.mp4");
        assert_eq!(gathered.big.mime, "video/mp4");
        let video = gathered.big.video.as_ref().unwrap();
        assert_eq!((video.width, video.height), (1080, 1920));
        assert_eq!(video.duration, Some(std::time::Duration::from_millis(7500)));
        assert_eq!(decrypted(&io.out, gathered.keys.unwrap()), expected);
        // The first slice, the headers of `wide`, `mdat` and `moov`, the body of `moov`,
        // then the slices after the first: never the video data but to send it.
        assert_eq!(io.reads[0], (0, SLICE));
        assert!(io.reads[1..4].iter().all(|(_, len)| *len == 16));
        let moov = (file.len() - (iphone_mov(b"hvc1", true).len() - 100)) as u64;
        assert_eq!(io.reads[3].0, moov);
        assert_eq!(io.reads[4].0, moov + 8);
        assert_eq!(io.reads[5], (SLICE as u64, SLICE));

        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Keep, false)).unwrap();
        assert!(gathered.keys.is_none() && gathered.big.rewritten);
        assert_eq!(io.parts, [Some(SLICE), None]);
        assert_eq!(io.out, expected);
    }

    /// What the browser found of a big video (its size and a poster frame) goes in its
    /// message; its length comes from its boxes when the browser found none.
    #[test]
    fn what_the_browser_found_of_a_big_video_goes_with_it() {
        use crate::files::{BrowserThumbnail, VideoMeta};

        let file = big_mov(SLICE);
        let poster = BrowserThumbnail {
            width: 320,
            height: 568,
            mime: "image/jpeg",
            bytes: [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3].as_slice().into(),
            blurhash: None,
        };
        let given = picked("IMG_0043.MOV", "video/quicktime", &file).with_video(VideoMeta {
            width: 720,
            height: 1280,
            duration: None,
            thumbnail: Some(poster),
        });
        let mut io = FakeIo::of(&file);
        let gathered = block_on(gather(&mut io, &given, Metadata::Keep, true)).unwrap();
        let video = gathered.big.video.unwrap();
        assert_eq!((video.width, video.height), (720, 1280));
        assert_eq!(video.duration, Some(std::time::Duration::from_millis(7500)));
        let small = video.thumbnail.expect("the poster");
        assert_eq!(
            (small.width, small.height, small.mime),
            (320, 568, "image/jpeg")
        );
    }

    /// A video's boxes read a few bytes at a time say what they say read whole, for a
    /// `moov` at the end or at the start; a file that does not add up is no movie, and
    /// nothing panics on it.
    #[test]
    fn a_movie_read_in_slices_is_the_movie_read_whole() {
        let at_end = big_mov(5000);
        let small = iphone_mov(b"avc1", false);
        // `moov` right after `ftyp`, as a streaming MP4 has it.
        let mut at_start = small[..20].to_vec();
        at_start.extend_from_slice(&small[100..]);
        at_start.extend_from_slice(&small[20..100]);
        for file in [&at_end, &small, &at_start] {
            let whole = Movie::read(file);
            assert!(whole.is_some());
            let mut io = FakeIo::of(file);
            let head = &file[..file.len().min(SLICE)];
            assert_eq!(
                block_on(read_movie(&mut io, head, file.len() as u64)),
                whole
            );
        }
        for end in (0..at_end.len()).step_by(97) {
            let cut = &at_end[..end];
            let mut io = FakeIo::of(cut);
            let movie = block_on(read_movie(&mut io, cut, cut.len() as u64));
            assert_eq!(movie, Movie::read(cut), "{end}");
        }
        // A `moov` larger than is read: no movie, and nothing of it read.
        let mut huge = small[..28].to_vec();
        huge.extend_from_slice(&((MAX_MOOV + 9) as u32).to_be_bytes());
        huge.extend_from_slice(b"moov");
        huge.resize(huge.len() + MAX_MOOV as usize + 1, 0);
        let mut io = FakeIo::of(&huge);
        assert_eq!(
            block_on(read_movie(&mut io, &huge[..64], huge.len() as u64)),
            None
        );
        assert!(io.reads.iter().all(|(_, len)| *len <= 16));
    }

    /// The upload goes to the server's media API under its own path; the session is
    /// given in a header, never in the address.
    #[test]
    fn the_upload_address_is_under_the_servers_path() {
        for (server, upload) in [
            (
                "https://example.org",
                "https://example.org/_matrix/media/v3/upload",
            ),
            (
                "https://example.org/",
                "https://example.org/_matrix/media/v3/upload",
            ),
            (
                "https://example.org/matrix/",
                "https://example.org/matrix/_matrix/media/v3/upload",
            ),
            (
                "http://127.0.0.1:6167?x=1#y",
                "http://127.0.0.1:6167/_matrix/media/v3/upload",
            ),
        ] {
            let url = upload_url(&url::Url::parse(server).unwrap()).unwrap();
            assert_eq!(url.as_str(), upload, "{server}");
        }
    }

    /// The server's answer: where the file is, a session it did not take, or why not in
    /// a few safe words; an answer too long or not understood is no address.
    #[test]
    fn the_servers_answer_to_an_upload_is_read() {
        let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
        assert_eq!(
            answer(200, r#"{"content_uri":"mxc://example.org/abc"}"#),
            Ok(OwnedMxcUri::from("mxc://example.org/abc"))
        );
        let not_understood = failed("the server's answer was not understood");
        assert_eq!(
            answer(200, r#"{"content_uri":"https://x/y"}"#),
            not_understood
        );
        assert_eq!(answer(200, "<html>"), not_understood);
        assert_eq!(answer(200, &" ".repeat(MAX_ANSWER + 1)), not_understood);
        // Too long to read, its status still counts.
        let long = " ".repeat(MAX_ANSWER + 1);
        assert_eq!(answer(401, &long), Err(UploadError::Unauthorized));
        assert_eq!(answer(413, &long), failed("too large for the server"));
        assert_eq!(answer(502, &long), failed("the server said: 502"));
        assert_eq!(answer(401, ""), Err(UploadError::Unauthorized));
        assert_eq!(answer(0, ""), failed("the server could not be reached"));
        assert_eq!(answer(413, ""), failed("too large for the server"));
        assert_eq!(
            answer(400, r#"{"errcode":"M_TOO_LARGE","error":"big"}"#),
            failed("too large for the server")
        );
        assert_eq!(answer(429, ""), failed("the server asks to slow down"));
        assert_eq!(answer(403, ""), failed("the server did not allow it"));
        assert_eq!(answer(502, "Bad gateway"), failed("the server said: 502"));
        let Err(UploadError::Failed(why)) = answer(
            500,
            &format!(
                r#"{{"errcode":"M_UNKNOWN","error":"broke\u001b[31m{}"}}"#,
                "x".repeat(300)
            ),
        ) else {
            panic!("not a failure");
        };
        assert!(
            why.starts_with("the server said: 500 M_UNKNOWN: broke"),
            "{why}"
        );
        assert!(
            !why.contains('\u{1b}') && why.chars().count() <= 120,
            "{why}"
        );
    }

    /// The end of the browser's upload: an answer too long to read is never copied and
    /// its status still counts (a 401 renews the session, a 413 is too large); the bar
    /// reaches 100% only once the server has taken the file, never for a failure.
    #[test]
    fn the_browsers_upload_ends_on_the_status_and_fills_its_bar_only_when_taken() {
        let failed = |why: &str| Err(UploadError::Failed(why.to_owned()));
        let long = Some(MAX_ANSWER + 1);
        let never = || -> String { panic!("a long answer was copied") };
        let mut bars = Vec::new();
        let mut progress = |sent, total| bars.push((sent, total));
        assert_eq!(
            upload_answered(401, long, never, 10, &mut progress),
            Err(UploadError::Unauthorized)
        );
        assert_eq!(
            upload_answered(413, long, never, 10, &mut progress),
            failed("too large for the server")
        );
        assert_eq!(
            upload_answered(502, long, never, 10, &mut progress),
            failed("the server said: 502")
        );
        assert_eq!(
            upload_answered(200, long, never, 10, &mut progress),
            failed("the server's answer was not understood")
        );
        assert_eq!(
            upload_answered(0, None, never, 10, &mut progress),
            failed("the server could not be reached")
        );
        assert_eq!(
            upload_answered(413, Some(2), || "{}".to_owned(), 10, &mut progress),
            failed("too large for the server")
        );
        assert_eq!(
            upload_answered(
                200,
                Some(40),
                || r#"{"content_uri":"mxc://example.org/abc"}"#.to_owned(),
                10,
                &mut progress
            ),
            Ok(OwnedMxcUri::from("mxc://example.org/abc"))
        );
        assert_eq!(bars, [(10, 10)], "full only for the file taken");
    }

    /// A session the server does not take is renewed once and the upload tried again;
    /// where it cannot be renewed (here: no session to renew), the upload fails saying
    /// so, and is not tried again. Any other failure is said as it is.
    #[tokio::test]
    async fn an_upload_refused_for_its_session_is_tried_again_after_renewal_only() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let open = Door::default();
        let uri = OwnedMxcUri::from("mxc://example.org/abc");
        let mut io = FakeIo {
            answers: vec![Ok(uri.clone())],
            ..FakeIo::default()
        };
        let mut told = Vec::new();
        let done = upload_renewing(&mut io, &client, &open, "video/mp4", |sent, total| {
            told.push((sent, total))
        })
        .await;
        assert_eq!(done, Ok(uri));
        assert_eq!(io.uploads, [("video/mp4".to_owned(), 0)]);
        assert_eq!(told.len(), 2);

        let mut io = FakeIo {
            answers: vec![
                Err(UploadError::Unauthorized),
                Ok(OwnedMxcUri::from("mxc://a/b")),
            ],
            ..FakeIo::default()
        };
        let done = upload_renewing(&mut io, &client, &open, ENCRYPTED_TYPE, |_, _| {}).await;
        assert_eq!(done, Err(SESSION_REFUSED.to_owned()));
        assert_eq!(io.uploads.len(), 1);

        let mut io = FakeIo {
            answers: vec![Err(UploadError::Failed("too large for the server".into()))],
            ..FakeIo::default()
        };
        let done = upload_renewing(&mut io, &client, &open, ENCRYPTED_TYPE, |_, _| {}).await;
        assert_eq!(done, Err("too large for the server".to_owned()));
    }

    /// A session the server refused is renewed with its refresh token, and the upload
    /// tried again once, with the new token. Against a stand-in server here, which
    /// answers the renewal (and the question of its versions).
    #[tokio::test]
    async fn a_renewed_session_carries_the_upload_on() {
        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let seen = Arc::clone(&seen);
                tokio::spawn(async move {
                    // The whole request, so that closing does not cut the answer off.
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let head_end = loop {
                        let read = stream.read(&mut buffer).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
                    let length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    while request.len() < head_end + length {
                        match stream.read(&mut buffer).await {
                            Ok(read) if read > 0 => request.extend_from_slice(&buffer[..read]),
                            _ => break,
                        }
                    }
                    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
                    let body = if path.ends_with("/refresh") {
                        r#"{"access_token":"renewed","refresh_token":"second"}"#
                    } else {
                        r#"{"versions":["v1.11"]}"#
                    };
                    seen.lock().unwrap().push(path);
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(answer.as_bytes()).await;
                });
            }
        });
        let client = Client::builder()
            .homeserver_url(format!("http://{address}"))
            .build()
            .await
            .unwrap();
        let session = MatrixSession {
            meta: SessionMeta {
                user_id: "@me:example.org".try_into().unwrap(),
                device_id: "STANDIN".into(),
            },
            tokens: SessionTokens {
                access_token: "first".into(),
                refresh_token: Some("refresh".into()),
            },
        };
        client
            .restore_session(AuthSession::Matrix(session))
            .await
            .unwrap();

        let open = Door::default();
        let uri = OwnedMxcUri::from("mxc://example.org/renewed");
        let mut io = FakeIo {
            answers: vec![Err(UploadError::Unauthorized), Ok(uri.clone())],
            ..FakeIo::default()
        };
        let done = upload_renewing(&mut io, &client, &open, ENCRYPTED_TYPE, |_, _| {}).await;
        assert_eq!(done, Ok(uri));
        assert_eq!(
            io.tokens,
            [Some("first".to_owned()), Some("renewed".to_owned())]
        );
        let asked = asked.lock().unwrap().clone();
        assert_eq!(
            asked
                .iter()
                .filter(|path| path.ends_with("/refresh"))
                .count(),
            1,
            "{asked:?}"
        );
    }

    /// The page is frozen while the first upload is on its way, and again while the session is
    /// renewed: nothing goes on before it has its place again, and nothing is lost.
    #[tokio::test]
    async fn an_upload_is_neither_renewed_nor_begun_again_behind_the_write_fence() {
        use std::sync::atomic::AtomicUsize;
        use std::time::Duration;

        use matrix_sdk::authentication::matrix::MatrixSession;
        use matrix_sdk::{AuthSession, SessionMeta, SessionTokens};
        use serde_json::json;

        use crate::matrix::spaces::fake;

        let fence = tokio::sync::watch::Sender::new(false);
        let freezes = fence.clone();
        let renews = |request: &fake::Request| request.path.ends_with("/refresh");
        let answer = move |request: &fake::Request| {
            renews(request).then(|| {
                freezes.send_replace(true);
                let tokens = json!({ "access_token": "renewed", "refresh_token": "second" });
                fake::Reply::Json(tokens.to_string())
            })
        };
        let server = fake::Server::answering(json!({}), Box::new(answer)).await;
        let client = Client::builder().homeserver_url(&server.url);
        let client = client.build().await.unwrap();
        let session = MatrixSession {
            meta: SessionMeta {
                user_id: "@me:localhost".try_into().unwrap(),
                device_id: "STANDIN".into(),
            },
            tokens: SessionTokens {
                access_token: "first".into(),
                refresh_token: Some("refresh".into()),
            },
        };
        let session = AuthSession::Matrix(session);
        client.restore_session(session).await.unwrap();

        let uri = OwnedMxcUri::from("mxc://localhost/renewed");
        let mut io = FakeIo {
            answers: vec![Err(UploadError::Unauthorized), Ok(uri.clone())],
            ..FakeIo::default()
        };
        // (Twice for each upload.)
        let told = AtomicUsize::new(0);
        let progress = |_, _| {
            if told.fetch_add(1, Ordering::SeqCst) == 0 {
                fence.send_replace(true);
            }
        };
        let renewed = || server.requests().iter().filter(|r| renews(r)).count();
        let door = Door::behind(&fence);
        let done = upload_renewing(&mut io, &client, &door, ENCRYPTED_TYPE, progress);
        let mut done = std::pin::pin!(done);
        for (renewals, uploads) in [(0, 1), (1, 1)] {
            let waits = tokio::time::timeout(Duration::from_millis(500), done.as_mut()).await;
            assert!(waits.is_err(), "{waits:?}");
            assert_eq!(
                (renewed(), told.load(Ordering::SeqCst)),
                (renewals, 2 * uploads)
            );
            fence.send_replace(false);
        }
        assert_eq!(done.await, Ok(uri));
        assert_eq!((renewed(), told.load(Ordering::SeqCst)), (1, 4));
    }

    /// Each upload's step decides what a cancel does, whichever of the task and the
    /// cancel comes first: before the message is handed to the send queue the upload
    /// stops and nothing is sent (its task queues nothing and says nothing more); while
    /// it is being handed over, the task answers once it is in the queue (sent) or could
    /// not be (not sent); once queued, the answer is that it was sent.
    #[test]
    fn a_cancel_stops_an_upload_only_before_its_message_is_queued() {
        let uploading = Control::default();
        assert_eq!(uploading.cancel(), Some(false));
        assert!(!uploading.begin_queueing(), "queued after a cancel");
        assert_eq!(uploading.end(Err("cancelled".into())), None);

        let crossed = Control::default();
        assert!(crossed.begin_queueing());
        assert_eq!(crossed.cancel(), None);
        assert_eq!(
            crossed.end(Ok(())),
            Some(BigUploadState::Cancelled { sent: true })
        );
        assert_eq!(crossed.step(), Step::Ended);

        let refused = Control::default();
        assert!(refused.begin_queueing());
        assert_eq!(refused.cancel(), None);
        assert_eq!(
            refused.end(Err("the message about it could not be queued".into())),
            Some(BigUploadState::Cancelled { sent: false })
        );

        let queued = Control::default();
        assert!(queued.begin_queueing());
        assert_eq!(queued.end(Ok(())), Some(BigUploadState::Sent));
        assert_eq!(queued.step(), Step::Queued);
        assert_eq!(queued.cancel(), Some(true));

        let failed = Control::default();
        assert_eq!(
            failed.end(Err("too large for the server".into())),
            Some(BigUploadState::Failed("too large for the server".into()))
        );
        assert_eq!(failed.cancel(), Some(false));
    }

    /// A big file is not uploaded, encrypted or not, while nobody says whether the room it is for
    /// is encrypted; and its upload does not wait for that for ever.
    #[tokio::test]
    async fn no_big_file_goes_to_a_room_that_nobody_can_say_is_not_encrypted() {
        use std::time::Duration;

        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::timeline::RoomExt as _;
        use serde_json::json;

        use crate::matrix::spaces::fake;

        const ASKS: &str = "/state/m.room.encryption";
        let error = |status, code: &str| {
            fake::Reply::Status(status, format!(r#"{{"errcode":"{code}","error":"no"}}"#))
        };
        let unknown = "the room could not be asked whether it is encrypted";
        for (answer, ends) in [
            (
                fake::Reply::Never,
                BigUploadState::Failed(unknown.to_owned()),
            ),
            (
                error(500, "M_UNKNOWN"),
                BigUploadState::Failed(unknown.to_owned()),
            ),
            (error(404, "M_NOT_FOUND"), BigUploadState::Sent),
        ] {
            let opening = AtomicBool::new(true);
            let server = fake::Server::answering(
                json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } }),
                Box::new(move |request| {
                    let path = request.path.as_str();
                    if path.contains(ASKS) {
                        // (The SDK asks, too, as the room opens, which waits for an answer.)
                        match opening.swap(false, Ordering::SeqCst) {
                            true => Some(error(500, "M_UNKNOWN")),
                            false => Some(answer.clone()),
                        }
                    } else if fake::asks_for_the_limit(request) {
                        Some(fake::Reply::Json(fake::UPLOADS.into()))
                    } else if path.contains("/upload") {
                        let uri = r#"{"content_uri":"mxc://localhost/big"}"#;
                        Some(fake::Reply::Json(uri.into()))
                    } else if path.contains("/send/") {
                        Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
                    } else {
                        None
                    }
                }),
            )
            .await;
            let client = fake::impatient_client(&server, Duration::from_secs(600)).await;
            let room = client.get_room(room_id!("!room:localhost")).unwrap();
            let timeline = Arc::new(room.timeline().await.unwrap());
            let asked = |what: &str| {
                let requests = server.requests();
                requests.iter().filter(|r| r.path.contains(what)).count()
            };
            let (events, mut told) = crate::matrix::matrix_event_channel();
            let lanes = Lanes::new(events.clone(), Default::default(), Default::default());
            let mut uploads = BigUploads::new(client, events);
            let file = Started {
                upload: 1,
                attempt: 1,
                file: picked("a.bin", "", &noise(5_000)),
                caption: None,
                thread: None,
                reply_to: None,
                metadata: Metadata::Keep,
            };
            uploads.start(file, timeline, lanes, Door::default()).await;
            let end = async {
                loop {
                    let event = told.recv().await.expect("the worker goes on");
                    if let MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) = event {
                        match state {
                            BigUploadState::Encrypting => panic!("it is not said to be"),
                            BigUploadState::Uploading { .. } => {}
                            end => return end,
                        }
                    }
                }
            };
            let end = tokio::time::timeout(Duration::from_secs(20), end)
                .await
                .unwrap_or_else(|_| panic!("waited for ever: {ends:?}"));
            assert_eq!(end, ends);
            let uploaded = usize::from(ends == BigUploadState::Sent);
            assert_eq!(asked("/media/v3/upload"), uploaded, "{ends:?}");
            assert_eq!(asked(ASKS), 2, "{ends:?}");
        }
    }

    /// A pause holds up the bytes of a file, and those of a video's small picture, which go after
    /// them. It goes when the pause is over.
    #[tokio::test]
    async fn a_big_file_waits_for_the_end_of_a_pause() {
        use std::time::Duration;

        use matrix_sdk::ruma::room_id;
        use matrix_sdk_ui::timeline::RoomExt as _;
        use serde_json::json;

        use crate::files::{BrowserThumbnail, VideoMeta};
        use crate::matrix::spaces::fake;

        let door = Door::default();
        door.pause();
        let pauses = door.clone();
        let rooms = json!({ "join": { "!room:localhost": fake::joined(false, vec![]) } });
        let answer = move |request: &fake::Request| {
            let path = request.path.as_str();
            if path.contains("/state/m.room.encryption") {
                let none = r#"{"errcode":"M_NOT_FOUND","error":"no"}"#;
                Some(fake::Reply::Status(404, none.into()))
            } else if fake::asks_for_the_limit(request) {
                Some(fake::Reply::Json(fake::UPLOADS.into()))
            } else if path.contains("/media/v3/upload") {
                pauses.pause();
                let uri = r#"{"content_uri":"mxc://localhost/big"}"#;
                Some(fake::Reply::Json(uri.into()))
            } else if path.contains("/send/") {
                Some(fake::Reply::Json(r#"{"event_id":"$sent"}"#.into()))
            } else {
                None
            }
        };
        let server = fake::Server::answering(rooms, Box::new(answer)).await;
        let client = fake::impatient_client(&server, Duration::from_secs(10)).await;
        let room = client.get_room(room_id!("!room:localhost")).unwrap();
        let timeline = Arc::new(room.timeline().await.unwrap());
        let (events, mut told) = crate::matrix::matrix_event_channel();
        let lanes = Lanes::new(events.clone(), Default::default(), Default::default());
        let mut uploads = BigUploads::new(client, events);
        let small = BrowserThumbnail {
            width: 320,
            height: 568,
            mime: "image/jpeg",
            bytes: [0xff, 0xd8, 0xff, 0xe0, 1, 2, 3].as_slice().into(),
            blurhash: None,
        };
        let video = picked("a.mov", "video/quicktime", &big_mov(SLICE)).with_video(VideoMeta {
            width: 720,
            height: 1280,
            duration: None,
            thumbnail: Some(small),
        });
        let file = Started {
            upload: 1,
            attempt: 1,
            file: video,
            caption: None,
            thread: None,
            reply_to: None,
            metadata: Metadata::Keep,
        };
        uploads.start(file, timeline, lanes, door.clone()).await;
        let mut sent = std::pin::pin!(async {
            loop {
                let event = told.recv().await.expect("the worker goes on");
                if let MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) = event {
                    match state {
                        BigUploadState::Encrypting | BigUploadState::Uploading { .. } => {}
                        end => return end,
                    }
                }
            }
        });
        for (starts, uploaded) in [(1, 0), (2, 1)] {
            let waits = tokio::time::timeout(Duration::from_millis(700), sent.as_mut()).await;
            assert!(waits.is_err(), "{waits:?}");
            let requests = server.requests();
            let bytes = requests
                .iter()
                .filter(|r| r.path.contains("/media/v3/upload"));
            assert_eq!(bytes.count(), uploaded);
            door.resume(starts);
        }
        let end = tokio::time::timeout(Duration::from_secs(20), sent).await;
        assert_eq!(end.expect("it goes on"), BigUploadState::Sent);
        let requests = server.requests();
        let bytes = requests
            .iter()
            .filter(|r| r.path.contains("/media/v3/upload"));
        assert_eq!(bytes.count(), 2);
    }

    /// The worker answers every cancel once: an upload on its way is stopped (its task
    /// ends) and nothing was sent; one whose message was queued before the cancel came
    /// was sent, and is not stopped; one not known (never started, or failed and
    /// forgotten) sent nothing; one being queued is left to its task to answer.
    #[tokio::test]
    async fn the_worker_answers_a_cancel_with_whether_the_file_was_sent() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, mut answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client, events);
        /// Set when the task holding it ends (an abort drops it).
        struct Ends(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        // An upload at `step`, whose task waits for ever: whether it ended.
        fn add(
            uploads: &mut BigUploads,
            upload: u64,
            step: Step,
        ) -> Arc<std::sync::atomic::AtomicBool> {
            let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let ends = Ends(Arc::clone(&ended));
            let task = uploads.tasks.spawn(async move {
                let _ends = ends;
                std::future::pending::<()>().await;
            });
            let control = Arc::new(Control::default());
            if let Ok(mut now) = control.0.lock() {
                *now = step;
            }
            uploads.running.insert(
                upload,
                Running {
                    attempt: 2,
                    task,
                    control,
                    rest: Rest::of(1),
                },
            );
            ended
        }
        let mut answer = || match answers.try_recv() {
            Ok(MatrixEvent::BigUpload(update)) => Some((update.upload, update.state)),
            _ => None,
        };
        let (events, _) = crate::matrix::matrix_event_channel();
        let lanes = Lanes::new(events, Default::default(), Default::default());
        let on_its_way = add(&mut uploads, 1, Step::Uploading);
        let queued = add(&mut uploads, 2, Step::Queued);
        add(&mut uploads, 3, Step::Queueing { cancel: false });

        uploads.cancel(1, &lanes).await;
        assert_eq!(
            answer(),
            Some((1, BigUploadState::Cancelled { sent: false }))
        );
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(
            on_its_way.load(std::sync::atomic::Ordering::SeqCst),
            "the upload went on"
        );
        assert!(!uploads.running.contains_key(&1));

        uploads.cancel(2, &lanes).await;
        assert_eq!(
            answer(),
            Some((2, BigUploadState::Cancelled { sent: true }))
        );
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert!(!queued.load(std::sync::atomic::Ordering::SeqCst));

        uploads.cancel(9, &lanes).await;
        assert_eq!(
            answer(),
            Some((9, BigUploadState::Cancelled { sent: false }))
        );

        uploads.cancel(3, &lanes).await;
        assert_eq!(answer(), None, "its task answers");
        assert_eq!(
            uploads.running[&3].control.step(),
            Step::Queueing { cancel: true }
        );
        uploads.stop().await;
    }

    /// At the end of the session, an upload whose message is in the send queue already
    /// is no longer noted as under way, also where its task had not removed the note yet
    /// (it is stopped there): the send queue sends it, and the next start must not tell
    /// it as not sent. One still uploading stays noted. Before, a task stopped between
    /// the two left the note, and the file was told as not sent (attached again, it went
    /// twice).
    #[tokio::test]
    async fn an_upload_in_the_send_queue_is_not_told_as_cut_off_after_the_session_ends() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client.clone(), events);
        for (upload, step) in [(1, Step::Queued), (2, Step::Uploading)] {
            let task = uploads.tasks.spawn(std::future::pending::<()>());
            let control = Arc::new(Control::default());
            if let Ok(mut now) = control.0.lock() {
                *now = step;
            }
            uploads.running.insert(
                upload,
                Running {
                    attempt: 1,
                    task,
                    control,
                    rest: Rest::of(1),
                },
            );
            uploads
                .under_way
                .note(Noted {
                    upload,
                    room_id: "!room:localhost".into(),
                    name: format!("{upload}.mp4"),
                    size: 1,
                    waiting: false,
                    handed: false,
                })
                .await;
        }
        uploads.stop().await;
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told, ["2.mp4"]);
    }

    /// A note whose write was cut short (its task stopped at the end of a session while
    /// the browser's store read before writing; here, as the fence holds it back) is
    /// written whole when the end of the session forgets the upload again: one whose
    /// message is in the send queue is not told as cut off at the next start. Before,
    /// that forget found nothing left to change, and wrote nothing.
    #[tokio::test]
    async fn a_note_whose_write_the_end_of_a_session_cut_short_is_written_whole() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client.clone(), events);
        let fence = Arc::new(AtomicBool::new(false));
        uploads.set_write_fence(Arc::clone(&fence));
        uploads
            .under_way
            .note(Noted {
                upload: 1,
                room_id: "!room:localhost".into(),
                name: "1.mp4".into(),
                size: 1,
                waiting: false,
                handed: false,
            })
            .await;
        // The task's forget, gone from memory but not from the store.
        fence.store(true, Ordering::SeqCst);
        uploads.under_way.forget(1).await;
        fence.store(false, Ordering::SeqCst);
        let in_store: Vec<String> = read_note(&client, UNDER_WAY)
            .await
            .0
            .into_iter()
            .map(|noted| noted.name)
            .collect();
        assert_eq!(in_store, ["1.mp4"]);
        // Its message is in the send queue.
        let control = Arc::new(Control::default());
        assert!(control.begin_queueing());
        assert_eq!(control.end(Ok(())), Some(BigUploadState::Sent));
        let task = uploads.tasks.spawn(std::future::pending::<()>());
        uploads.running.insert(
            1,
            Running {
                attempt: 1,
                task,
                control,
                rest: Rest::of(1),
            },
        );
        uploads.stop().await;
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told, Vec::<String>::new());
    }

    /// At the end of the session, an upload whose message is being handed to the send
    /// queue is given a moment to learn whether it is in it: one that is no longer
    /// noted as under way. One that takes longer than the wait is stopped and stays
    /// noted, and the end of the session waits no longer than that. Before, one being
    /// handed over was stopped at once and stayed noted: told as not sent at the next
    /// start, though the send queue sent it (attached again, it went twice).
    #[tokio::test(start_paused = true)]
    async fn an_upload_being_handed_to_the_send_queue_is_waited_for_at_the_end_of_the_session() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client.clone(), events);
        let mut controls = Vec::new();
        for upload in [1, 2] {
            let task = uploads.tasks.spawn(std::future::pending::<()>());
            let control = Arc::new(Control::default());
            assert!(control.begin_queueing());
            controls.push(Arc::clone(&control));
            uploads.running.insert(
                upload,
                Running {
                    attempt: 1,
                    task,
                    control,
                    rest: Rest::of(1),
                },
            );
            uploads
                .under_way
                .note(Noted {
                    upload,
                    room_id: "!room:localhost".into(),
                    name: format!("{upload}.mp4"),
                    size: 1,
                    waiting: false,
                    handed: false,
                })
                .await;
        }
        // The first is in the send queue a moment later; the second never learns.
        let first = Arc::clone(&controls[0]);
        let _queued = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            assert_eq!(first.end(Ok(())), Some(BigUploadState::Sent));
        });
        let begun = tokio::time::Instant::now();
        uploads.stop().await;
        assert!(begun.elapsed() < QUEUEING_WAIT + std::time::Duration::from_millis(100));
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told, ["2.mp4"]);
    }

    /// The message says what the SDK's would: the name as its body, or with a caption
    /// the caption as its body and the name as its file name; the type, the size, a
    /// video's size, length and poster. A big picture goes as a file.
    #[test]
    fn the_message_about_a_big_file_says_what_the_sdks_would() {
        use crate::images::BlurHash;

        let source = MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/big"));
        let video = BigFile {
            name: "clip.mp4".into(),
            mime: "video/mp4".into(),
            is_image: false,
            picture: None,
            video: Some(upload::Video {
                width: 1920,
                height: 1080,
                duration: Some(std::time::Duration::from_secs(90)),
                thumbnail: None,
                blurhash: BlurHash::parse("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            }),
            rewritten: false,
        };
        let poster = {
            let mut info = ThumbnailInfo::new();
            info.width = Some(800u32.into());
            Some((
                MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/poster")),
                Box::new(info),
            ))
        };
        let caption = TextMessageEventContent::plain("our holiday");
        let json = |message: MessageType| {
            serde_json::to_value(RoomMessageEventContent::new(message)).unwrap()
        };
        let sent = json(message_type(
            &video,
            75_000_000,
            source.clone(),
            Some(caption),
            poster,
        ));
        assert_eq!(sent["msgtype"], "m.video");
        assert_eq!(sent["body"], "our holiday");
        assert_eq!(sent["filename"], "clip.mp4");
        assert_eq!(sent["url"], "mxc://example.org/big");
        assert_eq!(sent["info"]["mimetype"], "video/mp4");
        assert_eq!(sent["info"]["size"], 75_000_000);
        assert_eq!(
            (sent["info"]["w"].clone(), sent["info"]["h"].clone()),
            (1920.into(), 1080.into())
        );
        assert_eq!(sent["info"]["duration"], 90_000);
        assert_eq!(sent["info"]["thumbnail_url"], "mxc://example.org/poster");
        assert_eq!(
            sent["info"]["xyz.amorgan.blurhash"],
            "LEHV6nWB2yk8pyo0adR*.7kCMdnj"
        );

        let mut file = video;
        file.name = "huge.png".into();
        file.mime = "image/png".into();
        file.video = None;
        let sent = json(message_type(&file, 60_000_000, source.clone(), None, None));
        assert_eq!(sent["msgtype"], "m.file");
        assert_eq!(sent["body"], "huge.png");
        assert!(sent.get("filename").is_none());
        assert_eq!(sent["info"]["mimetype"], "image/png");
        assert!(sent["info"].get("xyz.amorgan.blurhash").is_none());

        // A <= BIG_FILE photo spilled into big_upload keeps `m.image` with dimensions and thumbnail.
        let spilled_photo = BigFile {
            name: "holiday.png".into(),
            mime: "image/png".into(),
            is_image: true,
            picture: Some(crate::upload::Picture {
                width: 1600,
                height: 1200,
                thumbnail: None,
                blurhash: BlurHash::parse("LlMF%n00%#MwS|WCWEM{R*bbWBbH"),
            }),
            video: None,
            rewritten: false,
        };
        let sent = json(message_type(
            &spilled_photo,
            5_000_000,
            source.clone(),
            None,
            Some((
                MediaSource::Plain(OwnedMxcUri::from("mxc://example.org/small")),
                Box::new(ThumbnailInfo::new()),
            )),
        ));
        assert_eq!(sent["msgtype"], "m.image");
        assert_eq!(sent["body"], "holiday.png");
        assert_eq!(sent["info"]["mimetype"], "image/png");
        assert_eq!(sent["info"]["size"], 5_000_000);
        assert_eq!(
            (sent["info"]["w"].clone(), sent["info"]["h"].clone()),
            (1600.into(), 1200.into())
        );
        assert_eq!(sent["info"]["thumbnail_url"], "mxc://example.org/small");
        assert_eq!(
            sent["info"]["xyz.amorgan.blurhash"],
            "LlMF%n00%#MwS|WCWEM{R*bbWBbH"
        );

        file.mime = "audio/flac".into();
        let sent = json(message_type(&file, 60_000_000, source, None, None));
        assert_eq!(sent["msgtype"], "m.audio");
        assert_eq!(sent["info"]["size"], 60_000_000);
    }

    /// What is said of a big upload in the log or a `Debug` print holds nothing of the
    /// user's: no room, no name, no caption, no reason (which may be the server's).
    #[test]
    fn big_uploads_print_nothing_private() {
        let start = BigUploadCmd::Start {
            metadata: Metadata::Keep,
            upload: 3,
            attempt: 2,
            room_id: "!secret-room:example.org".into(),
            file: picked("secret-holiday.mov", "video/secret", &[1, 2, 3]),
            caption: Some(Outgoing::Text {
                plain: "secret caption".into(),
                html: None,
                mentions: None,
            }),
            reply_to: Some("$secret-event".into()),
        };
        assert_eq!(
            format!("{start:?}"),
            "Start(upload 3, attempt 2, 3 bytes, caption: true, reply: true)"
        );
        let failed = BigUploadUpdate {
            upload: 3,
            attempt: 2,
            state: BigUploadState::Failed("the server said: secret words".into()),
        };
        let shown = format!("{failed:?}");
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(
            format!("{:?}", BigUploadState::Uploading { sent: 5, total: 10 }),
            "Uploading(5/10)"
        );
        let cut = Interrupted {
            room_id: "!secret-room:example.org".into(),
            name: "secret-holiday.mov".into(),
            size: 3,
            waiting: false,
            maybe_sent: false,
        };
        assert_eq!(format!("{cut:?}"), "Interrupted(3 bytes)");
    }

    /// What is told of an upload cut off names its file as it is shown anywhere: its
    /// own name only, without control characters, of a bounded length, "file" if it has
    /// none. Before, the name was told as the browser gave it, path and all.
    #[tokio::test]
    async fn a_cut_off_upload_is_told_under_a_clean_name() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let noted = |upload: u64, name: String| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name,
            size: 5,
            waiting: false,
            handed: false,
        };
        // As an earlier version noted them.
        let all = [
            noted(1, "../../dir/clip\u{7}.pdf".into()),
            noted(2, " .. ".into()),
            noted(3, "x".repeat(500)),
        ];
        client
            .state_store()
            .set_custom_value(UNDER_WAY, encode(&all, 0))
            .await
            .unwrap();
        let told: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(told[..2], ["clip.pdf", "file"]);
        assert_eq!(crate::text::width(&told[2]), MAX_NOTED_NAME);
        assert!(told[2].ends_with('…'), "{}", told[2]);
    }

    /// A name of few columns but many bytes (characters that take no room) is noted
    /// within a bound in bytes too; and of a note too long to be read whole, what fits
    /// is read. Before, such a name was noted whole (tens of kilobytes for one file),
    /// and a note past the bytes read was told as nothing at all.
    #[tokio::test]
    async fn a_note_too_long_is_read_as_far_as_it_fits_and_names_are_bounded_in_bytes() {
        let wide = format!("a{}.mp4", "\u{200b}".repeat(10_000));
        let name = noted_name(&wide);
        assert!(name.len() <= MAX_NOTED_NAME_BYTES, "{}", name.len());
        assert!(name.starts_with('a') && name.ends_with('…'));

        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        // Forty notes of 3000 bytes each, as something else could have written them.
        let all: Vec<Noted> = (0..40)
            .map(|upload| Noted {
                upload,
                room_id: "!room:localhost".into(),
                name: format!("{upload}-{}", "x".repeat(3000)),
                size: 1,
                waiting: false,
                handed: false,
            })
            .collect();
        let bytes = encode(&all, 0);
        assert!(bytes.len() > MAX_NOTE_BYTES);
        client
            .state_store()
            .set_custom_value(UNDER_WAY, bytes)
            .await
            .unwrap();
        let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
        assert!((20..=21).contains(&told.len()), "{}", told.len());
        // Those past what was read are counted.
        assert_eq!(told.len() + more, 40);
        assert!(told[0].name.starts_with("0-x"), "{}", told[0].name);
        assert!(
            told.iter()
                .all(|cut| crate::text::width(&cut.name) == MAX_NOTED_NAME)
        );
    }

    /// A file waiting its turn behind an upload is noted as under way, so that a page
    /// closed before it goes has it told at the next start, by its clean name; one that
    /// went on, or was put away, is forgotten. Before, only the upload that ran was
    /// noted: those waiting behind it were lost without a word.
    #[tokio::test]
    async fn a_file_waiting_its_turn_is_told_at_the_next_start() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let uploads = BigUploads::new(client.clone(), events);
        let waiting = |upload: u64, name: &str, size: u64| WaitingFile {
            upload,
            name: name.to_owned(),
            size,
        };
        uploads
            .note_waiting(
                "!room:localhost",
                vec![
                    waiting(2, "../next\u{7}.mp4", 9),
                    waiting((1 << 62) + 1, "photo.png", 3),
                ],
            )
            .await;
        uploads
            .note_waiting("!room:localhost", vec![waiting(3, "gone.mp4", 4)])
            .await;
        uploads.forget_waiting(&[3]).await;
        assert_eq!(
            uploads.noted(),
            [
                (2, "next.mp4".to_owned()),
                ((1 << 62) + 1, "photo.png".to_owned())
            ]
        );
        let told: Vec<(String, u64, bool)> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| (cut.name, cut.size, cut.waiting))
            .collect();
        assert_eq!(
            told,
            [
                ("next.mp4".to_owned(), 9, true),
                ("photo.png".to_owned(), 3, true)
            ]
        );

        // A note that does not say whether it waited was of an upload that started.
        uploads.told().await;
        client
            .state_store()
            .set_custom_value(
                UNDER_WAY,
                br#"{"upload":1,"room_id":"!room:localhost","name":"film.mp4","size":5}"#.to_vec(),
            )
            .await
            .unwrap();
        let (told, _) = take_interrupted(&client, &AtomicBool::default()).await;
        assert_eq!(
            (told[0].name.as_str(), told[0].waiting),
            ("film.mp4", false)
        );
    }

    /// Past the most notes kept, the oldest file waiting its turn makes room, never an
    /// upload that started: that one is the most worth naming after a closed page. With
    /// only started ones noted, a new note is not taken. Each one left out is counted,
    /// and the next start has the count (one that ends meanwhile is counted no more).
    /// Before, the oldest note of all went, which was the upload under way, and the
    /// next start told fewer files than were lost, as if that were all.
    #[tokio::test]
    async fn waiting_notes_make_room_first_and_those_left_out_are_counted() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let note = |upload: u64, waiting: bool| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name: format!("{upload}.mp4"),
            size: 1,
            waiting,
            handed: false,
        };
        let under_way = UnderWay::new(client.clone());
        let numbers = |under_way: &UnderWay| -> Vec<u64> {
            under_way
                .noted
                .try_lock()
                .map(|notes| notes.all.iter().map(|noted| noted.upload).collect())
                .unwrap_or_default()
        };
        // The upload under way first, two files waiting, then more uploads up to the most.
        under_way.note(note(1, false)).await;
        under_way.note_all(vec![note(2, true), note(3, true)]).await;
        for upload in 4..=MAX_NOTED as u64 {
            under_way.note(note(upload, false)).await;
        }
        assert_eq!(numbers(&under_way).len(), MAX_NOTED);
        under_way.note(note(100, false)).await;
        under_way.note(note(101, true)).await;
        let noted = numbers(&under_way);
        assert_eq!(noted.len(), MAX_NOTED);
        assert_eq!(noted[0], 1, "the upload under way stays");
        assert!(!noted.contains(&2) && !noted.contains(&3), "{noted:?}");
        assert!(noted.contains(&100) && noted.contains(&101), "{noted:?}");

        // Only started ones: nothing makes room, the new one is not noted.
        under_way.forget(101).await;
        under_way.note(note(102, false)).await;
        under_way.note(note(103, true)).await;
        under_way.note(note(104, false)).await;
        let noted = numbers(&under_way);
        assert_eq!(noted.len(), MAX_NOTED);
        assert_eq!(noted[0], 1);
        assert!(noted.contains(&102), "{noted:?}");
        assert!(!noted.contains(&103) && !noted.contains(&104), "{noted:?}");

        // Left out: 2, 3, 103 and 104. One of them is put away, and is counted no more.
        under_way.forget(3).await;
        let (told, more) = take_interrupted(&client, &AtomicBool::default()).await;
        assert_eq!(told.len(), MAX_NOTED);
        assert_eq!(told[0].name, "1.mp4");
        assert_eq!(more, 3);
    }

    /// While the worker's write fence is up (a frozen page, or one another took the
    /// session from), the note of uploads under way is not written, nor taken from the
    /// store at a start; once it is down, the next write has them all. Before, the note
    /// was written whatever the fence said, over that of the page that had the session.
    #[tokio::test]
    async fn the_note_of_uploads_is_not_written_while_the_write_fence_is_up() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client.clone(), events);
        let fence = Arc::new(AtomicBool::new(true));
        uploads.set_write_fence(Arc::clone(&fence));
        let waiting = |upload: u64, name: &str| WaitingFile {
            upload,
            name: name.to_owned(),
            size: 1,
        };
        uploads
            .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
            .await;
        let store = client.state_store();
        assert_eq!(store.get_custom_value(UNDER_WAY).await.unwrap(), None);

        fence.store(false, Ordering::SeqCst);
        uploads
            .note_waiting("!room:localhost", vec![waiting(2, "two.png")])
            .await;
        // Taken at a start while the fence is up: nothing, and the note stays.
        assert!(
            take_interrupted(&client, &AtomicBool::new(true))
                .await
                .0
                .is_empty()
        );
        let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(names, ["one.png", "two.png"]);
    }

    /// Uploads a page cut off are kept until the app has told of them: a page closed
    /// before that has them told at the next start, with those cut off since; once
    /// told, they are not told again. Before, they were removed from the store as the
    /// session started, and a page closed before its rooms were listed (when they are
    /// told) lost them without a word.
    #[tokio::test]
    async fn uploads_cut_off_are_kept_until_they_are_told() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let uploads = BigUploads::new(client.clone(), events);
        let note = |upload: u64, name: &str| Noted {
            upload,
            room_id: "!room:localhost".into(),
            name: name.to_owned(),
            size: 1,
            waiting: false,
            handed: false,
        };
        let store = client.state_store();
        let names = || async {
            take_interrupted(&client, &AtomicBool::default())
                .await
                .0
                .into_iter()
                .map(|cut| cut.name)
                .collect::<Vec<String>>()
        };
        store
            .set_custom_value(UNDER_WAY, encode(&[note(1, "one.mp4")], 0))
            .await
            .unwrap();
        assert_eq!(names().await, ["one.mp4"]);
        // The page closed before they were told: told at the next start.
        assert_eq!(names().await, ["one.mp4"]);
        // Another cut off since (numbers start again with each page).
        store
            .set_custom_value(UNDER_WAY, encode(&[note(1, "two.mp4")], 0))
            .await
            .unwrap();
        assert_eq!(names().await, ["one.mp4", "two.mp4"]);
        uploads.told().await;
        assert!(names().await.is_empty());
    }

    /// After a pause the app says which uploads are still under way: only those stay
    /// noted (a forget the paused worker dropped leaves no note behind), and the note is
    /// written even where that changes nothing (a write the fence held back is made up).
    /// A file noted again keeps its place.
    #[tokio::test]
    async fn after_a_pause_only_the_uploads_the_app_still_has_stay_noted() {
        let client = Client::builder()
            .homeserver_url("http://127.0.0.1:1")
            .build()
            .await
            .unwrap();
        let (events, _answers) = crate::matrix::matrix_event_channel();
        let mut uploads = BigUploads::new(client.clone(), events);
        let fence = Arc::new(AtomicBool::new(false));
        uploads.set_write_fence(Arc::clone(&fence));
        let waiting = |upload: u64, name: &str| WaitingFile {
            upload,
            name: name.to_owned(),
            size: 1,
        };
        uploads
            .note_waiting(
                "!room:localhost",
                vec![waiting(1, "one.png"), waiting(2, "two.png")],
            )
            .await;
        // Frozen: the forget of 2 never comes, nor is 3's note written.
        fence.store(true, Ordering::SeqCst);
        uploads
            .note_waiting("!room:localhost", vec![waiting(3, "three.png")])
            .await;
        fence.store(false, Ordering::SeqCst);
        let in_store = || async {
            read_note(&client, UNDER_WAY)
                .await
                .0
                .into_iter()
                .map(|noted| noted.name)
                .collect::<Vec<String>>()
        };
        assert_eq!(in_store().await, ["one.png", "two.png"]);
        // All of them are still under way: nothing changes, and the note is written all
        // the same, 3's with it.
        uploads.keep(&[1, 2, 3]).await;
        assert_eq!(in_store().await, ["one.png", "two.png", "three.png"]);
        // Told again on resume: 1 keeps its place.
        uploads
            .note_waiting("!room:localhost", vec![waiting(1, "one.png")])
            .await;
        uploads.keep(&[1, 3]).await;
        assert_eq!(
            uploads.noted(),
            [(1, "one.png".to_owned()), (3, "three.png".to_owned())]
        );
        let names: Vec<String> = take_interrupted(&client, &AtomicBool::default())
            .await
            .0
            .into_iter()
            .map(|cut| cut.name)
            .collect();
        assert_eq!(names, ["one.png", "three.png"]);
    }

    /// A big file sent through the worker into an encrypted room arrives as the SDK's
    /// own would: one message with an `EncryptedFile` that another session of ours
    /// (made before the send, so the room's key reaches it) downloads and decrypts back
    /// to the same bytes, the hash over all slices checked. Natively the bytes are in
    /// memory and the SDK uploads them ([`MemoryIo`]); the slices, the keys and the
    /// message are those of the browser's way.
    ///
    /// `MATRIX_RAT_TEST_USER=alice MATRIX_RAT_TEST_PASSWORD=alicepass cargo test
    /// big_upload -- --ignored` against `scripts/dev-homeserver.sh`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a local homeserver"]
    async fn a_big_file_sent_in_slices_is_decrypted_by_another_session() {
        use std::time::Duration;

        use matrix_sdk::config::SyncSettings;
        use matrix_sdk::media::{MediaFormat, MediaRequestParameters};
        use matrix_sdk::room::MessagesOptions;
        use matrix_sdk::ruma::api::client::room::create_room::v3::Request as CreateRoom;
        use matrix_sdk::ruma::events::room::encryption::RoomEncryptionEventContent;
        use matrix_sdk::ruma::events::{
            AnySyncMessageLikeEvent, AnySyncTimelineEvent, InitialStateEvent, SyncMessageLikeEvent,
        };

        use super::super::{MatrixCmd, spawn};
        use crate::paths::Paths;

        let homeserver = std::env::var("MATRIX_RAT_TEST_HOMESERVER")
            .unwrap_or_else(|_| "http://127.0.0.1:6167".to_owned());
        let username = std::env::var("MATRIX_RAT_TEST_USER").expect("MATRIX_RAT_TEST_USER");
        let password = std::env::var("MATRIX_RAT_TEST_PASSWORD").expect("MATRIX_RAT_TEST_PASSWORD");
        let run = std::process::id();

        // The other session first: its keys are on the server before the file is sent.
        let other = Client::builder()
            .homeserver_url(&homeserver)
            .build()
            .await
            .unwrap();
        other
            .matrix_auth()
            .login_username(&username, &password)
            .initial_device_display_name("big upload reader")
            .send()
            .await
            .unwrap();
        other.sync_once(SyncSettings::default()).await.unwrap();
        let mut create = CreateRoom::new();
        create.name = Some(format!("big upload {run}"));
        create.initial_state = vec![
            InitialStateEvent::with_empty_state_key(
                RoomEncryptionEventContent::with_recommended_defaults(),
            )
            .to_raw_any(),
        ];
        let room_id = other
            .create_room(create)
            .await
            .unwrap()
            .room_id()
            .to_owned();

        let root = std::env::temp_dir().join(format!("matrix-rat-big-upload-{run}"));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            log_dir: root.join("log"),
            runtime_dir: root.join("run"),
            profile: "it".into(),
        };
        paths.create_dirs().unwrap();
        let name = format!("big-{run}.bin");
        let bytes = noise(2 * SLICE + 54_321);
        let (handle, mut events) = spawn(paths);
        handle.send(MatrixCmd::LoginPassword {
            homeserver,
            username,
            password: password.into(),
        });
        let sending = async {
            let mut started = false;
            let mut seen = Vec::new();
            loop {
                match events.recv().await.expect("worker stopped") {
                    MatrixEvent::LoginFailed(err) | MatrixEvent::Error(err) => panic!("{err}"),
                    MatrixEvent::Rooms(rooms)
                        if !started && rooms.iter().any(|room| room.id == room_id.as_str()) =>
                    {
                        started = true;
                        handle.send(MatrixCmd::OpenRoom {
                            room_id: room_id.to_string(),
                            generation: 1,
                        });
                        handle.send(MatrixCmd::BigUpload(BigUploadCmd::Start {
                            metadata: Metadata::Keep,
                            upload: 1,
                            attempt: 1,
                            room_id: room_id.to_string(),
                            file: picked(&name, "", &bytes),
                            caption: None,
                            reply_to: None,
                        }));
                    }
                    MatrixEvent::BigUpload(BigUploadUpdate { state, .. }) => match state {
                        BigUploadState::Sent => return seen,
                        BigUploadState::Failed(why) => panic!("not sent: {why}"),
                        going => seen.push(going),
                    },
                    _ => {}
                }
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(90), sending)
            .await
            .expect("timed out sending the big file");
        assert_eq!(seen.first(), Some(&BigUploadState::Encrypting));
        assert!(
            seen.iter()
                .any(|state| matches!(state, BigUploadState::Uploading { .. })),
            "{seen:?}"
        );

        // The other session reads it.
        let reading = async {
            loop {
                other.sync_once(SyncSettings::default()).await.unwrap();
                let room = other.get_room(&room_id).expect("the room");
                let found = room.messages(MessagesOptions::backward()).await.unwrap();
                for event in found.chunk {
                    let Ok(AnySyncTimelineEvent::MessageLike(
                        AnySyncMessageLikeEvent::RoomMessage(SyncMessageLikeEvent::Original(
                            message,
                        )),
                    )) = event.raw().deserialize()
                    else {
                        continue;
                    };
                    let MessageType::File(file) = message.content.msgtype else {
                        continue;
                    };
                    if file.body != name {
                        continue;
                    }
                    return file;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let file = tokio::time::timeout(Duration::from_secs(60), reading)
            .await
            .expect("the other session never read the message");
        assert!(matches!(file.source, MediaSource::Encrypted(_)));
        assert_eq!(
            file.info.as_ref().and_then(|info| info.size),
            UInt::new(bytes.len() as u64)
        );
        let request = MediaRequestParameters {
            source: file.source.clone(),
            format: MediaFormat::File,
        };
        let fetched = other
            .media()
            .get_media_content(&request, false)
            .await
            .unwrap();
        assert!(fetched == bytes, "the file came back different");

        handle.send(MatrixCmd::Shutdown);
        while events.recv().await.is_some() {}
        if let Some(room) = other.get_room(&room_id) {
            let _ = room.leave().await;
        }
        let _ = other.matrix_auth().logout().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
