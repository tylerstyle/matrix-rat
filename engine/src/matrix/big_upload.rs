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
//! | File | Holds |
//! |---|---|
//! | `slices.rs` | the file read in slices, encrypted and gathered; what is asked of the place it runs in |
//! | `browser.rs` | that place in the browser: its `File`, the `Blob`, the upload with XMLHttpRequest |
//! | `server_answer.rs` | what the server says to the browser's own upload |
//! | `sending.rs` | one file from its first slice to its message in the send queue |
//! | `control.rs` | whether a cancel still comes in time |
//! | `notes.rs` | the uploads under way, noted in the store for the next start |
//!
//! All but `browser.rs` is built on both targets (natively only tests make a big file,
//! `slices::MemoryIo`). In here is what the app asks and is told, and the uploads of a session:
//! begun, cancelled, waiting their turn, and stopped at its end.

#[cfg(target_family = "wasm")]
mod browser;
mod control;
mod notes;
mod sending;
#[cfg(any(target_family = "wasm", test))]
mod server_answer;
mod slices;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use control::{Control, Step};
use matrix_sdk::Client;
use matrix_sdk_ui::timeline::Timeline;
use notes::{Noted, UNTOLD, UnderWay, fenced};
use sending::send;

use super::MatrixEvent;
use super::direct::Door;
use super::lanes::{Lanes, Rest};
use crate::files::PickedFile;
use crate::format::Outgoing;
use crate::logsafe;
use crate::picture_metadata::Metadata;
use crate::rt::{self, JoinSet};

pub(super) use notes::SentNotes;
pub(crate) use notes::noted_name;
pub use notes::{Interrupted, take_interrupted};
pub use sending::Started;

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

    /// For the tests: something panics the next time that notes are to be forgotten.
    #[cfg(test)]
    pub(super) fn next_forget_panics(&self) {
        let panics = &self.under_way.panics;
        panics.store(true, std::sync::atomic::Ordering::SeqCst);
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

#[cfg(test)]
mod tests;
