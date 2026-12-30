//! The uploads under way, noted in the store of the login: a page can be closed or killed at any
//! moment, and the next start tells what did not finish.

pub(in crate::matrix) mod left;

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use matrix_sdk::Client;

use super::QUEUEING_WAIT;
use crate::locks::lock_or_recover;
use crate::matrix::answer::{Missed, afterwards, caught_within};
use crate::matrix::requests::STEP;
use crate::text::truncate;
use crate::{logsafe, upload};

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

/// Where the uploads under way are noted in the store of the login.
const UNDER_WAY: &[u8] = b"matrix-rat.big-uploads-under-way";

/// Where those a page cut off are kept from the start that found them until the app
/// has told of them ([`super::BigUploadCmd::Told`]): a page closed in between has them told at
/// the next start.
pub(super) const UNTOLD: &[u8] = b"matrix-rat.big-uploads-untold";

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

/// How long a send waits for the store to forget a note after it did not do so in time once.
const AGAIN: Duration = Duration::from_secs(1);

/// An upload under way, as noted in the store.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Noted {
    pub(super) upload: u64,
    pub(super) room_id: String,
    pub(super) name: String,
    pub(super) size: u64,
    /// A file waiting its turn, never started ([`super::BigUploadCmd::Waiting`]). A note
    /// without it is of an upload that started.
    #[serde(default)]
    pub(super) waiting: bool,
    /// The message about it was being handed to the send queue: it may have been sent.
    #[serde(default)]
    pub(super) handed: bool,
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
pub(super) struct UnderWay {
    client: Client,
    pub(super) noted: Arc<tokio::sync::Mutex<Notes>>,
    /// The worker's write fence ([`super::BigUploads::set_write_fence`]).
    pub(super) fence: Arc<AtomicBool>,
    /// How often notes were asked to be forgotten, also while [`Self::noted`] is held.
    #[cfg(test)]
    pub(super) forgets: Arc<std::sync::atomic::AtomicUsize>,
    /// Whether the next time that notes are to be forgotten is a panic.
    #[cfg(test)]
    pub(super) panics: Arc<AtomicBool>,
}

/// The uploads under way: those noted, and those past [`MAX_NOTED`], only counted.
#[derive(Default)]
pub(super) struct Notes {
    pub(super) all: Vec<Noted>,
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
    pub(super) fn new(client: Client) -> Self {
        Self {
            client,
            noted: Arc::default(),
            fence: Arc::default(),
            #[cfg(test)]
            forgets: Arc::default(),
            #[cfg(test)]
            panics: Arc::default(),
        }
    }

    /// `noted` is under way (again, for another attempt).
    pub(super) async fn note(&self, noted: Noted) {
        self.note_all(vec![noted]).await;
    }

    /// Each of `noted` is under way, in one write. Past [`MAX_NOTED`], the oldest file
    /// waiting its turn makes room: an upload that started (or failed, to be tried
    /// again) is the one most worth naming, and is never dropped for another. With
    /// nothing waiting to drop, the new one is not noted. The one left out is counted
    /// either way: the next start tells how many were not sent, not only those named.
    pub(super) async fn note_all(&self, noted: Vec<Noted>) {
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
    pub(super) async fn handed(&self, upload: u64, handed: bool) {
        let mut notes = self.noted.lock().await;
        let mut all = notes.all.iter_mut();
        if let Some(noted) = all.find(|other| other.upload == upload && other.handed != handed) {
            noted.handed = handed;
            self.write(&mut notes).await;
        }
    }

    /// The upload numbered `upload` is no longer under way.
    pub(super) async fn forget(&self, upload: u64) {
        self.forget_all(&[upload]).await;
    }

    /// The uploads numbered `uploads` are no longer under way, in one write.
    pub(super) async fn forget_all(&self, uploads: &[u64]) {
        #[cfg(test)]
        self.forgets.fetch_add(1, Ordering::SeqCst);
        #[cfg(test)]
        assert!(
            !self.panics.swap(false, Ordering::SeqCst),
            "a panic on purpose"
        );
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
    pub(super) async fn keep(&self, uploads: &[u64]) {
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
/// ([`super::BigUploadCmd::Waiting`]), once they go on as a send of files
/// (`MatrixCmd::SendFiles`): each is forgotten as its file reaches the send queue or is
/// refused, and those left once the send is answered (`upload::Uploads`), also where the
/// session ends first. The app is told of the send then; what it would say back reaches
/// a worker that has left the session. Before, it was the app's to say, and a session
/// that ended first kept the notes: files that went were told as not sent at the next
/// start.
///
/// The app hears what became of a file only once its note is gone, and what is sent next in the
/// room waits for that. A store that hangs holds up neither for good: each step has a limit, and
/// nothing goes wrong with a send because of its notes. What is left of them then goes at its end,
/// or at the end of the session.
#[derive(Clone)]
pub(in crate::matrix) struct SentNotes {
    under_way: UnderWay,
    /// The numbers not forgotten yet, by the place of their file in the send.
    left: Arc<std::sync::Mutex<Vec<Option<u64>>>>,
    /// Whether the store did not forget in time what it was last asked to.
    is_late: Arc<AtomicBool>,
}

impl SentNotes {
    /// Those with the numbers `noted`, by the places of their files.
    pub(super) fn of(under_way: UnderWay, noted: Vec<u64>) -> Self {
        Self {
            under_way,
            left: Arc::new(std::sync::Mutex::new(noted.into_iter().map(Some).collect())),
            is_late: Arc::default(),
        }
    }

    /// The file at `place` in the send went to the send queue, was refused, or is taken out: its
    /// note goes. Taken off the list only once that is done, so that a send stopped meanwhile
    /// forgets it again; a write it cut short is then made whole (`Notes::unwritten`).
    pub(in crate::matrix) async fn forget(&self, place: usize) {
        let noted = lock_or_recover(&self.left).get(place).copied().flatten();
        let Some(upload) = noted else {
            return;
        };
        let goes = async {
            self.under_way.forget(upload).await;
            if let Some(left) = lock_or_recover(&self.left).get_mut(place) {
                *left = None;
            }
        };
        self.in_time(goes).await;
    }

    /// The send is answered: the notes left go.
    pub(in crate::matrix) async fn forget_all(&self) {
        self.in_time(self.all_go()).await;
    }

    /// The session ends, and with it the send: the notes left go, if the store has them gone soon.
    pub(in crate::matrix) async fn forget_all_at_the_end(&self) {
        afterwards("big_upload::sent_notes", QUEUEING_WAIT, self.all_go()).await;
    }

    /// Does `step`, for as long as a send can wait for it. With a store that hangs that is once
    /// [`STEP`], and not again for each file: the next steps have a moment ([`AGAIN`]), until one
    /// is done in time.
    async fn in_time(&self, step: impl Future<Output = ()>) {
        let is_late = self.is_late.load(Ordering::Relaxed);
        let limit = if is_late { AGAIN } else { STEP };
        let missed = |why| why == Missed::Late;
        let done = async {
            step.await;
            false
        };
        let is_late = caught_within("big_upload::sent_notes", limit, missed, done).await;
        self.is_late.store(is_late, Ordering::Relaxed);
    }

    /// The notes left go. With none left, a write cut short is still made whole
    /// (`Notes::unwritten`).
    async fn all_go(&self) {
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
    pub(in crate::matrix) fn is_done(&self) -> bool {
        lock_or_recover(&self.left).iter().all(Option::is_none)
    }
}

/// The big uploads that were under way when this login's last page stopped (closed,
/// killed, or the session ended), and how many more were (past those noted), with those
/// an earlier start found and the app did not tell of yet. No longer noted as under
/// way: kept until the app has told of them ([`super::BigUploadCmd::Told`]). At the start of a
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
pub(super) fn fenced(fence: &AtomicBool) -> bool {
    fence.load(Ordering::SeqCst) || crate::matrix::is_browser_write_fenced_any()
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

#[cfg(test)]
mod tests;
