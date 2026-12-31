//! Big and spilled files in the browser, the app's side. A file the
//! page holds ([`PickedFile`], either over [`crate::files::BIG_FILE`] or spilled past the
//! 20 MB cumulative in-memory batch budget) is sent around the send queue
//! (`matrix::big_upload`) strictly one at a time in pick order: until its message is in
//! the queue, the app shows a stand-in for it at the end of its conversation (`"◌ sending"`
//! while queued, `"◌ encrypting…"` and then `"◌ uploading 45%"` while active), with
//! Cancel (Del). Any in-memory files picked after a held file wait behind it in pick order
//! as `"◌ waiting"` stand-ins (also cancellable with Del). Text written meanwhile goes out
//! at once; the files land in pick order as each finishes.
//!
//! All other files go through the send queue, in the browser and in the terminal app: the worker
//! gets such a send at once, so that what is written after it goes out after it. Before a file is
//! in the queue it is read and made ready, and what was sent before it in its room goes first. If
//! that takes longer than a second (`SHOWN_AFTER` in `with_worker.rs`) the files not there yet have
//! stand-ins as well, which say `"◌ sending"` and can be taken back (Del), also while they are read. A small
//! picture is there sooner, and nothing flickers. Such a stand-in stays until the conversation
//! shows the message itself, which Del takes back as any that is on its way.
//!
//! Each upload is a small state machine: queued (waiting for any preceding `SendFiles` run
//! or active upload) -> running (encrypting, then uploading) until the worker says it was
//! sent (the stand-in goes: the queue's own message shows) or why not. A failed one waits
//! on its stand-in, to be tried again (the page still holds the file) or discarded. A
//! cancelled one leaves the conversation at once and (if active) waits for the worker's
//! answer, which says whether nothing was sent or the file had finished uploading and its
//! message was in the send queue already (it goes out). Every start is a new attempt; what
//! an earlier attempt or another session says is dropped. A reload loses the file, and the
//! failure says to attach it again.
//!
//! In this file is what the app keeps of all of these. The order they go in is in `one_by_one.rs` and
//! `behind.rs`, files that are with the worker in `with_worker.rs`, the lines that stand for them in
//! the conversation in `stand_ins.rs`, Del and trying again in `cancel.rs`, and what the next start
//! is told of them in `noted.rs`. Which of them a store names as its session ends is in
//! `still_noted.rs`.

mod behind;
mod cancel;
mod noted;
mod one_by_one;
mod stand_ins;
mod still_noted;
mod with_worker;

use std::collections::HashMap;

use noted::NotLost;
use with_worker::{Asked, ReadNow};

use super::attach::Scope;
use crate::files::{PickedFile, Source};
use crate::format::Outgoing;
use crate::matrix::Interrupted;
use crate::upload::Chosen;

pub(super) use behind::DeferredSend;

/// The big uploads of the session, by their numbers.
#[derive(Default)]
pub(crate) struct BigUploads {
    list: Vec<BigUpload>,
    deferred: Vec<DeferredSend>,
    read_now: Vec<ReadNow>,
    /// The worker may answer that it was too late, and the user is to hear that: also if the whole
    /// send is answered by then.
    asked: Vec<Asked>,
    /// Known from a restart of the connection until the rooms of the next session come: what
    /// that found noted is told of before them (`App::on_big_uploads_interrupted`, in `noted.rs`).
    not_lost: Vec<NotLost>,
    /// Uploads numbered so far; kept by `clear`, so an answer from before a logout is
    /// never taken for one of the next session.
    next: u64,
    /// Deferred file stand-in ids (separate from `next` so `BigUpload` ids stay contiguous).
    next_deferred: u64,
    /// Monotonic pick-order sequence across both `BigUpload` and `DeferredFile` stand-ins.
    order: u64,
    /// Uploads a closed or killed page cut off, as the worker found them noted at the
    /// start: told once the rooms are listed.
    interrupted: Vec<Interrupted>,
    /// How many more there were, past those the worker noted.
    interrupted_more: usize,
    /// Files that waited behind a big upload and went to the worker: the numbers they
    /// are noted under, by send, until it answers (`App::on_big_upload_send_finished`).
    /// The worker forgets those notes itself; these stay kept on resume until then
    /// (`App::renote_big_uploads`). Also that of a file that the user took out meanwhile, which
    /// does no harm: to keep a note that is gone brings nothing back (`BigUploadCmd::Keep`).
    dispatched: HashMap<u64, Vec<u64>>,
    /// The uploads a page cut off were told of in this session: the worker is told so
    /// again on every resume (`App::renote_big_uploads`), as it may have dropped the word.
    told: bool,
}

/// Hand-written: names, captions and rooms stay out of logs; counts say enough.
impl std::fmt::Debug for BigUploads {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BigUploads")
            .field("list", &self.list)
            .field("deferred", &self.deferred)
            .field("read_now", &self.read_now.len())
            .field("asked", &self.asked.len())
            .field("not_lost", &self.not_lost.len())
            .field("next", &self.next)
            .field(
                "interrupted",
                &self.interrupted.len().saturating_add(self.interrupted_more),
            )
            .finish()
    }
}

impl BigUploads {
    /// Forgets every upload (a logout: the worker stops them), keeping the count.
    pub(super) fn clear(&mut self) {
        let Self {
            list,
            deferred,
            read_now,
            asked,
            not_lost,
            interrupted,
            interrupted_more,
            dispatched,
            told,
            // The counts go on.
            next: _,
            next_deferred: _,
            order: _,
        } = self;
        list.clear();
        deferred.clear();
        read_now.clear();
        asked.clear();
        not_lost.clear();
        // Those of the session that ended, not told yet, are not the next one's.
        interrupted.clear();
        *interrupted_more = 0;
        dispatched.clear();
        *told = false;
    }

    /// Marks in-flight big uploads as failed (so the user sees they did not complete and
    /// can retry them) and drops cancelling uploads on a session/worker restart (`A4-1`, `A4-4`).
    /// Queued ones fail too: the send they waited for, or the next start, would go to a
    /// worker that is not there.
    pub(super) fn fail_running_on_restart(&mut self) -> bool {
        let mut changed = false;
        self.list.retain(|upload| {
            if upload.phase == Phase::Cancelling {
                changed = true;
                false
            } else {
                true
            }
        });
        for upload in &mut self.list {
            if upload.running() {
                upload.phase = Phase::Failed("Connection restarted".to_owned());
                upload.wait_for_send = None;
                changed = true;
            }
        }
        changed
    }

    /// Some upload is still on its way (queued, encrypting, or uploading): leaving the
    /// page loses it.
    pub(crate) fn running(&self) -> bool {
        self.list.iter().any(BigUpload::running) || !self.deferred.is_empty()
    }

    /// Bytes of `Source::Bytes` held in deferred mixed-batch sends waiting behind a big
    /// upload.
    pub(super) fn deferred_in_memory_bytes(&self) -> u64 {
        self.deferred
            .iter()
            .flat_map(|d| d.files.iter())
            .filter_map(|file| match &file.chosen.source {
                Source::Bytes { data, .. } => Some(data.len() as u64),
                Source::Path(_) | Source::Picked(_) => None,
            })
            .fold(0u64, u64::saturating_add)
    }

    /// Whether any deferred send still references a temporary file at `path`.
    pub(super) fn holds_deferred_path(&self, path: &std::path::Path) -> bool {
        self.deferred
            .iter()
            .flat_map(|d| d.files.iter())
            .any(|file| file.chosen.path() == Some(path))
    }

    /// Whether any deferred send still holds `voice` (`uploads N3`).
    pub(super) fn holds_deferred_voice(&self, voice: &super::voice::VoiceNote) -> bool {
        self.deferred
            .iter()
            .flat_map(|d| d.files.iter())
            .any(|file| voice.matches_source(&file.chosen.source))
    }

    /// The small files that wait behind a large one, each with its conversation.
    pub(super) fn behind(&self) -> impl Iterator<Item = (&Scope, &Chosen)> {
        self.deferred.iter().flat_map(|send| {
            let files = send.files.iter();
            files.map(|file| (&send.scope, &file.chosen))
        })
    }

    /// Whether those of `send` do.
    pub(super) fn is_behind(&self, send: u64) -> bool {
        self.deferred.iter().any(|waits| waits.send_id == send)
    }

    /// The large files that are on their way or wait to be tried again. Not one that was cancelled.
    fn not_cancelled(&self) -> impl Iterator<Item = &BigUpload> {
        let all = self.list.iter();
        all.filter(|upload| upload.phase != Phase::Cancelling)
    }

    /// The room of each of these.
    pub(super) fn rooms_of_large(&self) -> impl Iterator<Item = &str> {
        self.not_cancelled().map(|upload| upload.scope.0.as_str())
    }

    /// Whether `upload` is one of these.
    pub(super) fn is_on_its_way(&self, upload: u64) -> bool {
        self.not_cancelled().any(|it| it.id == upload)
    }

    /// Some upload to room `room_id` is on its way or waits to be tried again: the room
    /// stays listed, where its stand-in and its bar lead. A cancelled one does not
    /// count: it is no longer shown.
    pub(super) fn in_room(&self, room_id: &str) -> bool {
        self.rooms_of_large().any(|room| room == room_id)
            || self.deferred.iter().any(|d| d.scope.0 == room_id)
            || self.read_now.iter().any(|send| send.scope.0 == room_id)
    }
}

/// One big file on its way.
struct BigUpload {
    id: u64,
    order: u64,
    /// The worker's attempt at it: one more for each try.
    attempt: u32,
    /// The conversation it goes to: where its stand-in shows.
    scope: Scope,
    /// Event id of the message its thread starts at, in a thread.
    thread_root: Option<String>,
    file: PickedFile,
    /// As shown (cleaned).
    name: String,
    size: u64,
    caption: Option<Outgoing>,
    reply_to: Option<String>,
    /// The room is encrypted (as far as the app knew at the start): it is encrypted
    /// before it uploads.
    encrypted: bool,
    /// How its stand-in shows who sent it and when.
    sender: String,
    sender_id: Option<String>,
    time: String,
    /// The day it started on: its stand-in shares the day of the messages around it
    /// (no day line of its own), and is dated as they are once that day is over.
    date: jiff::civil::Date,
    sent_at: Option<u64>,
    /// Optional `SendFiles` id that precedes this upload in the same mixed batch and must
    /// finish queuing before this upload starts (`H3-2`).
    wait_for_send: Option<u64>,
    phase: Phase,
    /// Noted in the worker as waiting its turn (`BigUploadCmd::Waiting`).
    noted: bool,
}

/// Hand-written: the room, the name and the caption are the user's.
impl std::fmt::Debug for BigUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BigUpload")
            .field("id", &self.id)
            .field("attempt", &self.attempt)
            .field("thread", &self.thread_root.is_some())
            .field("size", &self.size)
            .field("caption", &self.caption.is_some())
            .field("reply", &self.reply_to.is_some())
            .field("encrypted", &self.encrypted)
            .field("phase", &self.phase)
            .finish_non_exhaustive()
    }
}

/// Where an upload is.
#[derive(Clone, PartialEq, Eq)]
enum Phase {
    /// Waiting in FIFO order for an earlier `SendFiles` batch or active big upload.
    Queued,
    Encrypting,
    Uploading {
        sent: u64,
        total: u64,
    },
    /// Why not, in a few words (maybe the server's).
    Failed(String),
    /// The session ended in the middle of handing over its message (`BigUploadState::Unsure`).
    /// It can be tried again as a failed one, once the user has looked.
    Unsure,
    /// Cancelled: no longer shown, waiting for the worker to say whether its message had
    /// gone to the send queue already.
    Cancelling,
}

/// Hand-written: a reason may be the server's words.
impl std::fmt::Debug for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Queued => f.write_str("Queued"),
            Self::Encrypting => f.write_str("Encrypting"),
            Self::Uploading { sent, total } => write!(f, "Uploading({sent}/{total})"),
            Self::Failed(_) => f.write_str("Failed"),
            Self::Unsure => f.write_str("Unsure"),
            Self::Cancelling => f.write_str("Cancelling"),
        }
    }
}

impl BigUpload {
    /// On its way: queued, encrypting, or uploading.
    fn running(&self) -> bool {
        matches!(
            self.phase,
            Phase::Queued | Phase::Encrypting | Phase::Uploading { .. }
        )
    }

    /// Currently handed to the worker (`BigUploadCmd::Start` in flight).
    fn active(&self) -> bool {
        matches!(self.phase, Phase::Encrypting | Phase::Uploading { .. })
    }

    /// Where a new attempt starts.
    fn first_phase(&self) -> Phase {
        if self.encrypted {
            Phase::Encrypting
        } else {
            Phase::Uploading {
                sent: 0,
                total: self.size,
            }
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(BigUploads {
    list,
    deferred,
    read_now,
    asked,
    not_lost,
    next,
    next_deferred,
    order,
    interrupted,
    interrupted_more,
    dispatched,
    told,
});

#[cfg(test)]
mod tests;
