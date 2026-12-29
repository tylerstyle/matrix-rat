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
//! While the page is paused, or another one has its place, no upload begins, no session is renewed
//! for one and nobody asks whether its room is encrypted: it waits ([`Door::opens`]). What is on its
//! way then may arrive. Nothing more is done for a room that the user has left meanwhile.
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

use matrix_sdk::encryption::MediaEncryptionInfo;
use matrix_sdk::ruma::events::room::message::{
    AudioInfo, AudioMessageEventContent, FileInfo, FileMessageEventContent,
    ImageMessageEventContent, MessageType, RoomMessageEventContentWithoutRelation,
    TextMessageEventContent, VideoInfo, VideoMessageEventContent,
};
use matrix_sdk::ruma::events::room::{EncryptedFile, ImageInfo, MediaSource, ThumbnailInfo};
use matrix_sdk::ruma::{OwnedMxcUri, UInt};
use matrix_sdk::{Client, Room};
use matrix_sdk_base::crypto::AttachmentEncryptor;
use matrix_sdk_ui::timeline::Timeline;
use tokio::sync::oneshot;

use super::direct::{Door, Unsaid};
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
    // (Asked of a room that was joined just now. The file stays, to be sent again.)
    let encrypted = door.encrypted_whenever(room, on_server::ENCRYPTED).await;
    let encrypted = encrypted.map_err(|unsaid| match unsaid {
        Unsaid::Blocked(blocked) => blocked.to_string(),
        Unsaid::Late | Unsaid::Failed(_) => {
            "the room could not be asked whether it is encrypted".to_owned()
        }
    })?;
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
    let uri = upload_renewing(&mut io, client, (door, room), content_type, progress).await?;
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
            may_go_on((door, room)).await?;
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

/// Ends when something may go up for `room` at the `door`, whenever that is, or says that the user
/// has left it.
async fn may_go_on((door, room): (&Door, &Room)) -> Result<(), String> {
    door.opens(room)
        .await
        .map_err(|blocked| blocked.to_string())
}

/// Uploads what `io` gathered for a room; a session the server does not accept is renewed once
/// (where it can be: `refresh_access_token`) and the upload tried again.
async fn upload_renewing<I: Io>(
    io: &mut I,
    client: &Client,
    place: (&Door, &Room),
    content_type: &str,
    mut progress: impl FnMut(u64, u64),
) -> Result<OwnedMxcUri, String> {
    may_go_on(place).await?;
    match io.upload(client, content_type, &mut progress).await {
        Ok(uri) => return Ok(uri),
        Err(UploadError::Failed(why)) => return Err(why),
        Err(UploadError::Unauthorized) => {}
    }
    // (A page that has lost its place could not save the new tokens, and the old ones would be
    // used up.)
    may_go_on(place).await?;
    if let Err(err) = client.refresh_access_token().await {
        tracing::warn!(why = %logsafe::kind(&err), "could not renew the session for a big upload");
        return Err(SESSION_REFUSED.to_owned());
    }
    may_go_on(place).await?;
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
mod tests;
