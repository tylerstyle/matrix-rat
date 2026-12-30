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
//! that takes longer than a second ([`SHOWN_AFTER`]) the files not there yet have stand-ins as
//! well, which say `"◌ sending"` and can be taken back (Del), also while they are read. A small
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

use std::collections::HashMap;
use std::time::Duration;

use super::App;
use super::attach::Scope;
use super::drafts::Hand;
use super::unsure::{LAST_MESSAGE, MAYBE_SENT, maybe_sent};
use crate::files::{PickedFile, Source};
use crate::format::Outgoing;
use crate::images::human_size;
use crate::matrix::{
    BigUploadCmd, BigUploadState, BigUploadUpdate, Interrupted, MatrixCmd, WaitingFile,
};
use crate::model::{ItemRef, LocalUpload, Message, OWN_NAME, SendState};
use crate::time::Instant;
use crate::upload::Chosen;

/// The worker notes a file waiting behind an upload under this number and up: the
/// uploads' own numbers count from 1, and stay far below.
const WAITING_FILE: u64 = 1 << 62;

/// The files of a send have stand-ins once it is with the worker for this long.
const SHOWN_AFTER: Duration = Duration::from_secs(1);

/// The stand-in of a file in the send queue waits no longer than this for the message, which is
/// there after a few milliseconds. It may have come and gone while the app was stopped.
const MESSAGE_WITHIN: Duration = Duration::from_secs(2);

/// What a failure adds: how to try again, and what a reload does.
const AGAIN: &str = "try again while this page is open; after a reload, attach the file again";

/// One in-memory file inside a [`DeferredSend`], with its own cancellable `"◌ waiting"`
/// stand-in id and pick-order sequence number (`uploads N3`).
pub(super) struct DeferredFile {
    pub(super) id: u64,
    pub(super) order: u64,
    pub(super) chosen: Chosen,
    pub(super) outgoing: crate::matrix::OutgoingFile,
}

/// A `SendFiles` group with stand-ins. In the browser an in-memory one that appeared *after* a
/// `Source::Picked` file (in the same mixed send or a later Send in the same scope): it waits
/// until that preceding big upload finishes, so files arrive in the room in pick order (`H3-2`,
/// `uploads N1`, `N3`, `N4`). Any other goes to the worker at once.
pub(super) struct DeferredSend {
    /// The big upload picked before it, whose end it waits for.
    pub(super) waits_for: Option<u64>,
    /// The worker has its files noted as waiting ([`WaitingFile`]).
    pub(super) noted: bool,
    pub(super) send_id: u64,
    pub(super) scope: Scope,
    pub(super) thread_root: Option<String>,
    pub(super) encrypted: bool,
    pub(super) sender: String,
    pub(super) sender_id: Option<String>,
    pub(super) time: String,
    /// The day the send started on, shared with messages around it (S1 dates).
    pub(super) date: jiff::civil::Date,
    pub(super) sent_at: Option<u64>,
    pub(super) files: Vec<DeferredFile>,
    pub(super) caption: Option<Outgoing>,
    pub(super) reply_to: Option<String>,
}

/// Hand-written: names, captions and rooms stay out of logs; counts say enough.
impl std::fmt::Debug for DeferredSend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredSend")
            .field("waits_for", &self.waits_for)
            .field("noted", &self.noted)
            .field("send_id", &self.send_id)
            .field("thread", &self.thread_root.is_some())
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

impl DeferredSend {
    /// Its stand-ins, waiting or (`reading`) being read, with their places in the order.
    fn messages(&self, reading: bool) -> impl Iterator<Item = (u64, Message)> + '_ {
        self.files.iter().enumerate().map(move |(idx, entry)| {
            let mut body = if let Some(voice) = &entry.outgoing.voice {
                format!(
                    "🎤 {} · {}",
                    entry.chosen.name,
                    crate::audio::clock(voice.duration)
                )
            } else {
                let kind = match &entry.chosen.source {
                    Source::Bytes { mime, video, .. } => {
                        if video.is_some() {
                            "video"
                        } else {
                            mime.split('/').next().unwrap_or_default()
                        }
                    }
                    Source::Path(_) | Source::Picked(_) => "",
                };
                let icon = match kind {
                    "video" => "🎞 ",
                    "audio" => "🔊",
                    _ => "📎",
                };
                format!(
                    "{icon} {} · {}",
                    entry.chosen.name,
                    human_size(entry.chosen.size)
                )
            };
            if idx == 0
                && let Some(Outgoing::Text { plain, .. }) = &self.caption
            {
                body.push('\n');
                body.push_str(plain);
            }
            (
                entry.order,
                Message {
                    id: format!("deferred-upload-{}", entry.id),
                    state: SendState::Sending,
                    sender: self.sender.clone(),
                    sender_id: self.sender_id.clone(),
                    time: self.time.clone(),
                    date: Some(self.date),
                    sent_at: self.sent_at,
                    encrypted: self.encrypted,
                    body,
                    own: true,
                    local: Some(LocalUpload {
                        id: entry.id,
                        encrypting: false,
                        waiting: !reading,
                        reading,
                        unsure: false,
                    }),
                    ..Message::default()
                },
            )
        })
    }
}

/// A send that is with the worker: the stand-ins of its files that are not in the conversation
/// yet.
struct ReadNow {
    send_id: u64,
    scope: Scope,
    /// When the worker got it.
    since: Instant,
    /// They are on the screen where the conversation is open: since it took too long
    /// ([`SHOWN_AFTER`]), or since it waited for a big upload. That stays so.
    shown: bool,
    files: Vec<FileOut>,
}

/// One file of a [`ReadNow`].
struct FileOut {
    /// Its place in the send, and in the order of all.
    at: usize,
    order: u64,
    /// Its stand-in. In the send queue it has the message's own number (`Message::item`).
    message: Message,
    /// Since when it is in the send queue. The message itself takes the stand-in's place.
    queued: Option<Instant>,
    /// What the server calls its message, if that is known already.
    went: Option<ItemRef>,
}

/// The user has asked the worker to take out a file (Del), and has heard nothing of the file since.
struct Asked {
    send: u64,
    at: usize,
    room_id: String,
}

/// A file that waited, and that the worker may still have noted ([`WaitingFile`]) though it is
/// not lost: as it is noted.
struct NotLost {
    room_id: String,
    name: String,
    size: u64,
}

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
    /// that found noted is told of before them ([`App::on_big_uploads_interrupted`]).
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

    /// The files of `send` go to the worker: the numbers of their notes as waiting, in
    /// their order, which the worker forgets as each goes on (`MatrixCmd::SendFiles`'s
    /// `noted`). Until it answers they are kept on resume.
    pub(super) fn noted_until_answered(&mut self, send: &DeferredSend) -> Vec<u64> {
        let noted: Vec<u64> = send
            .files
            .iter()
            .map(|file| WAITING_FILE + file.id)
            .collect();
        self.dispatched.insert(send.send_id, noted.clone());
        noted
    }

    /// Any file was sent in this session or an earlier one of this page: the worker may have
    /// notes of it.
    fn ever_noted(&self) -> bool {
        self.next > 0 || self.next_deferred > 0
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

    /// Takes the sends that wait (a restart hands them back to the composer: the worker
    /// never had them). Of those it had nothing is shown any more either.
    pub(super) fn take_deferred(&mut self) -> Vec<DeferredSend> {
        self.read_now.clear();
        self.asked.clear();
        std::mem::take(&mut self.deferred)
    }

    /// Some file that waits, or is with the worker, may have a stand-in.
    pub(super) fn shows_deferred(&self) -> bool {
        !self.deferred.is_empty() || !self.read_now.is_empty()
    }

    /// `send` goes to the worker. Its files are shown as on their way once that has taken a
    /// second ([`Self::beat`]); those that were shown as waiting stay.
    pub(super) fn show_as_read(&mut self, send: &DeferredSend) {
        let messages = send.messages(true).enumerate();
        self.read_now.push(ReadNow {
            send_id: send.send_id,
            scope: send.scope.clone(),
            since: Instant::now(),
            shown: send.waits_for.is_some(),
            files: messages
                .map(|(at, (order, message))| FileOut {
                    at,
                    order,
                    message,
                    queued: None,
                    went: None,
                })
                .collect(),
        });
    }

    /// The worker told of the file at `at` of `send`. In the send queue it is the message
    /// `queued`, and its stand-in stays until the conversation shows that. A refused one is shown
    /// no more. False if nothing of it was on the screen.
    pub(super) fn read_file_of(&mut self, send: u64, at: usize, queued: Option<&ItemRef>) -> bool {
        let Some(read) = self.read_now.iter_mut().find(|read| read.send_id == send) else {
            return false;
        };
        let Some(place) = read.files.iter().position(|file| file.at == at) else {
            return false;
        };
        match queued.filter(|_| read.shown) {
            Some(queued) => {
                let file = &mut read.files[place];
                file.message.item = Some(queued.clone());
                file.queued = Some(Instant::now());
            }
            None => {
                read.files.remove(place);
            }
        }
        read.shown
    }

    /// `send` is answered: none of its files is on its way to the send queue any more. False if
    /// nothing of it was on the screen.
    fn settled(&mut self, send: u64) -> bool {
        let Some(at) = self.read_now.iter().position(|read| read.send_id == send) else {
            return false;
        };
        let read = &mut self.read_now[at];
        let shown = read.shown;
        read.files.retain(|file| file.queued.is_some());
        if read.files.is_empty() {
            self.read_now.remove(at);
        }
        shown
    }

    /// The conversation `scope` is to show `messages`: the files among them need no stand-in. With
    /// a quick server one may be sent before the first list that has it is made, and stands there
    /// by what the server calls it.
    fn are_there(&mut self, scope: &Scope, messages: &[Message]) {
        let is_there = |item: &ItemRef| messages.iter().any(|it| it.item.as_ref() == Some(item));
        for read in self.read_now.iter_mut().filter(|read| read.scope == *scope) {
            read.files.retain(|file| {
                let mut called = file.message.item.iter().chain(&file.went);
                !called.any(is_there)
            });
        }
        self.read_now.retain(|read| !read.files.is_empty());
    }

    /// The message that is `number` in the send queue is called `event_id` by the server. False if
    /// it is none of these files.
    pub(super) fn went(&mut self, number: &str, event_id: &str) -> bool {
        let is_it = |item: &ItemRef| matches!(item, ItemRef::Transaction(its) if its == number);
        let mut files = self.read_now.iter_mut().flat_map(|read| &mut read.files);
        let Some(file) = files.find(|file| file.message.item.as_ref().is_some_and(is_it)) else {
            return false;
        };
        file.went = Some(ItemRef::Event(event_id.to_owned()));
        true
    }

    /// The time goes on: stand-ins come and go by themselves. True if some did.
    fn beat(&mut self) -> bool {
        let now = Instant::now();
        let mut changed = false;
        for read in &mut self.read_now {
            if !read.shown && now.saturating_duration_since(read.since) >= SHOWN_AFTER {
                read.shown = true;
                changed = true;
            }
            let before = read.files.len();
            read.files.retain(|file| {
                let waits = |since| now.saturating_duration_since(since) < MESSAGE_WITHIN;
                file.queued.is_none_or(waits)
            });
            changed |= read.files.len() < before;
        }
        self.read_now.retain(|read| !read.files.is_empty());
        changed
    }

    /// The file with the worker that has the stand-in `id`, and its send.
    fn with_the_worker(&self, id: u64) -> Option<(&ReadNow, &FileOut)> {
        let is_it = |shown: &Message| shown.local.is_some_and(|local| local.id == id);
        self.read_now.iter().find_map(|read| {
            let file = read.files.iter().find(|file| is_it(&file.message))?;
            Some((read, file))
        })
    }

    /// The worker says what becomes of the file at `at` of `send`: the room of that, if the user has
    /// pressed Del on it and has heard nothing of it since.
    pub(super) fn answered(&mut self, send: u64, at: usize) -> Option<String> {
        let mut asked = self.asked.iter();
        let place = asked.position(|asked| (asked.send, asked.at) == (send, at))?;
        Some(self.asked.remove(place).room_id)
    }

    /// The user is told of the files of `send` that were not sent: of all if there is no `at`.
    /// What the worker says of Del on them is no news then.
    pub(super) fn told_of(&mut self, send: u64, at: Option<usize>) {
        let is_told = |asked: &Asked| asked.send == send && at.is_none_or(|at| asked.at == at);
        self.asked.retain(|asked| !is_told(asked));
    }

    /// The user took out the file at `at` of `send`. The caption, if it was shown with that, goes
    /// with the next.
    pub(super) fn take_out(&mut self, send: u64, at: usize) {
        let Some(read) = self.read_now.iter_mut().find(|read| read.send_id == send) else {
            return;
        };
        if let Some(place) = read.files.iter().position(|file| file.at == at) {
            let gone = read.files.remove(place).message;
            if let Some((_, caption)) = gone.body.split_once('\n')
                && let Some(next) = read.files.get_mut(place)
            {
                next.message.body.push('\n');
                next.message.body.push_str(caption);
            }
        }
    }

    /// `file` of `send`, which was handed to `scope`, is back in the composer after a restart,
    /// or went just before it. If it had waited the worker has it noted, and the next session
    /// would tell of it as not sent (`App::on_big_uploads_interrupted`).
    pub(super) fn not_lost(&mut self, send: u64, scope: &Scope, file: &Chosen) {
        if self.dispatched.contains_key(&send) {
            self.not_lost.push(NotLost {
                room_id: scope.0.clone(),
                name: crate::matrix::noted_name(&file.name),
                size: file.size,
            });
        }
    }

    /// No send that was out will be answered any more (a restart).
    pub(super) fn forget_answers(&mut self) {
        self.dispatched.clear();
    }

    /// Of the files found cut off, and of those only counted (`more`), what is left without
    /// those known not to be lost. One of these that is not among the files found counts as one
    /// of the others: which ones they are the store does not say. (Its note may also have been
    /// gone already, if the worker crashed just as it was taken from the store.)
    fn only_lost(
        &mut self,
        mut cut_off: Vec<Interrupted>,
        mut more: usize,
    ) -> (Vec<Interrupted>, usize) {
        for file in std::mem::take(&mut self.not_lost) {
            let noted = cut_off.iter().position(|cut| {
                cut.waiting
                    && cut.size == file.size
                    && cut.room_id == file.room_id
                    && cut.name == file.name
            });
            match noted {
                Some(at) => {
                    cut_off.remove(at);
                }
                None => more = more.saturating_sub(1),
            }
        }
        (cut_off, more)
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

    /// Some upload to room `room_id` is on its way or waits to be tried again: the room
    /// stays listed, where its stand-in and its bar lead. A cancelled one does not
    /// count: it is no longer shown.
    pub(super) fn in_room(&self, room_id: &str) -> bool {
        self.list
            .iter()
            .any(|upload| upload.scope.0 == room_id && upload.phase != Phase::Cancelling)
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
    /// The session ended in the middle of handing over its message ([`BigUploadState::Unsure`]).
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

    /// Its stand-in in the conversation.
    fn message(&self) -> Message {
        // The icons of the timeline's own media messages.
        let kind = match self.file.video() {
            Some(_) => "video",
            None => self.file.mime().split('/').next().unwrap_or_default(),
        };
        let icon = match kind {
            "video" => "🎞 ",
            "audio" => "🔊",
            _ => "📎",
        };
        let mut body = format!("{icon} {} · {}", self.name, human_size(self.size));
        if let Some(Outgoing::Text { plain, .. }) = &self.caption {
            body.push('\n');
            body.push_str(plain);
        }
        let (state, upload, send_error) = match &self.phase {
            // A cancelled one is not shown (`big_upload_messages`).
            Phase::Queued | Phase::Encrypting | Phase::Cancelling => {
                (SendState::Sending, None, None)
            }
            Phase::Uploading { sent, total } => (SendState::Sending, Some((*sent, *total)), None),
            Phase::Failed(reason) => (SendState::Failed, None, Some(format!("{reason}; {AGAIN}"))),
            Phase::Unsure => (SendState::Failed, None, Some(MAYBE_SENT.to_owned())),
        };
        Message {
            id: format!("big-upload-{}", self.id),
            state,
            sender: self.sender.clone(),
            sender_id: self.sender_id.clone(),
            time: self.time.clone(),
            date: Some(self.date),
            sent_at: self.sent_at,
            encrypted: self.encrypted,
            body,
            own: true,
            upload,
            send_error,
            local: Some(LocalUpload {
                id: self.id,
                encrypting: self.phase == Phase::Encrypting,
                waiting: false,
                reading: false,
                unsure: self.phase == Phase::Unsure,
            }),
            ..Message::default()
        }
    }
}

impl App {
    /// Queues one big/spilled file to send to `scope` in pick order, returning its
    /// assigned upload id. Callers finish by invoking [`Self::pump_big_uploads`] and
    /// [`Self::show_big_uploads`] so at most one big upload runs on the worker at a time
    /// (`H3-1`, `H3-2`).
    pub(super) fn queue_big_upload(
        &mut self,
        scope: &Scope,
        file: &Chosen,
        caption: Option<Outgoing>,
        reply_to: Option<String>,
        wait_for_send: Option<u64>,
    ) -> Option<u64> {
        let Source::Picked(picked) = &file.source else {
            return None;
        };
        let encrypted = self
            .rooms
            .iter()
            .find(|room| room.id == scope.0)
            .is_some_and(|room| room.encrypted);
        let thread_root = scope
            .1
            .as_ref()
            .and(self.threads.open_root())
            .map(str::to_owned);
        let sender = self.own_name_in(&scope.0);
        let now = crate::time::Zone::Local.now();
        let sent_at = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok());
        self.big_uploads.next += 1;
        let id = self.big_uploads.next;
        self.big_uploads.order += 1;
        let order = self.big_uploads.order;
        let upload = BigUpload {
            id,
            order,
            attempt: 1,
            scope: scope.clone(),
            thread_root,
            file: picked.clone(),
            name: file.name.clone(),
            size: file.size,
            caption,
            reply_to,
            encrypted,
            sender,
            sender_id: self.user_id.clone(),
            time: now.strftime("%H:%M").to_string(),
            date: self.date_clock.day_of(&now),
            sent_at,
            wait_for_send,
            phase: Phase::Queued,
            noted: false,
        };
        self.big_uploads.list.push(upload);
        Some(id)
    }

    /// Id of the most recently queued/running big upload in `scope`, so a later Send in
    /// the same conversation chains behind it instead of overtaking spilled files
    /// (`uploads N4`).
    pub(super) fn last_pending_big_upload_in(&self, scope: &Scope) -> Option<u64> {
        self.big_uploads
            .list
            .iter()
            .rev()
            .find(|upload| upload.scope == *scope && upload.running())
            .map(|upload| upload.id)
    }

    /// Id of the last deferred in-memory `SendFiles` run waiting on `upload_id`, so a
    /// subsequent Send's `Picked` file waits for that deferred run before starting (`R3-3`).
    pub(super) fn last_deferred_send_after(&self, upload_id: u64) -> Option<u64> {
        self.big_uploads
            .deferred
            .iter()
            .rev()
            .find(|item| item.waits_for == Some(upload_id))
            .map(|item| item.send_id)
    }

    /// A `SendFiles` run with stand-ins. Behind a big upload (`waits_for`) it waits, and they
    /// say `"◌ waiting"` and can be cancelled (`H3-2`, `uploads N1`, `N3`); else the worker
    /// gets it now, and they are shown if that takes long. Its caption's text is held as the
    /// draft (`Hand::Files(send_id)`) by the caller. `noted`: the worker is to know of its files
    /// as waiting, for the next start to tell of them.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors send_attachments payload fields for deferred dispatch"
    )]
    pub(super) fn defer_small_send(
        &mut self,
        waits_for: Option<u64>,
        noted: bool,
        send_id: u64,
        scope: &Scope,
        files: Vec<Chosen>,
        outgoing: Vec<crate::matrix::OutgoingFile>,
        caption: Option<Outgoing>,
        reply_to: Option<String>,
    ) {
        let encrypted = self
            .rooms
            .iter()
            .find(|room| room.id == scope.0)
            .is_some_and(|room| room.encrypted);
        let thread_root = scope
            .1
            .as_ref()
            .and(self.threads.open_root())
            .map(str::to_owned);
        let sender = self.own_name_in(&scope.0);
        let now = crate::time::Zone::Local.now();
        let sent_at = crate::time::SystemTime::now()
            .duration_since(crate::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok());
        let entries = files
            .into_iter()
            .zip(outgoing)
            .map(|(chosen, outgoing)| {
                self.big_uploads.next_deferred += 1;
                self.big_uploads.order += 1;
                DeferredFile {
                    id: self.big_uploads.next_deferred,
                    order: self.big_uploads.order,
                    chosen,
                    outgoing,
                }
            })
            .collect();
        let send = DeferredSend {
            waits_for,
            noted,
            send_id,
            scope: scope.clone(),
            thread_root,
            encrypted,
            sender,
            sender_id: self.user_id.clone(),
            time: now.strftime("%H:%M").to_string(),
            date: self.date_clock.day_of(&now),
            sent_at,
            files: entries,
            caption,
            reply_to,
        };
        // Each is noted as under way: a page closed before they go has them told at the
        // next start.
        if send.noted {
            let files = send.files.iter().map(|file| WaitingFile {
                upload: WAITING_FILE + file.id,
                name: file.chosen.name.clone(),
                size: file.chosen.size,
            });
            self.note_waiting(scope, files.collect());
        }
        if send.waits_for.is_some() {
            self.big_uploads.deferred.push(send);
        } else {
            self.dispatch_deferred_send(send);
        }
    }

    /// Notes `files` of `scope`, waiting their turn, as under way in the worker, for the
    /// next start to tell of if the page closes first.
    fn note_waiting(&self, scope: &Scope, files: Vec<WaitingFile>) {
        if !files.is_empty() {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
                room_id: scope.0.clone(),
                files,
            }));
        }
    }

    /// The files of a deferred send are put away, not sent: no longer noted as waiting.
    pub(super) fn forget_waiting_files(&self, send: &DeferredSend) {
        self.forget_waiting(
            send.files
                .iter()
                .map(|file| WAITING_FILE + file.id)
                .collect(),
        );
    }

    /// `uploads` (uploads' numbers, or waiting files') are no longer noted as waiting.
    fn forget_waiting(&self, uploads: Vec<u64>) {
        if !uploads.is_empty() {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }));
        }
    }

    /// Uploads that wait their turn are noted as under way, once each (the worker notes
    /// the one that starts as it starts): one command for each conversation.
    pub(super) fn note_queued_uploads(&mut self) {
        let mut noting: Vec<(Scope, Vec<WaitingFile>)> = Vec::new();
        for upload in &mut self.big_uploads.list {
            if upload.phase == Phase::Queued && !upload.noted {
                upload.noted = true;
                let file = WaitingFile {
                    upload: upload.id,
                    name: upload.name.clone(),
                    size: upload.size,
                };
                match noting.iter_mut().find(|(scope, _)| *scope == upload.scope) {
                    Some((_, files)) => files.push(file),
                    None => noting.push((upload.scope.clone(), vec![file])),
                }
            }
        }
        for (scope, files) in noting {
            self.note_waiting(&scope, files);
        }
    }

    /// After a pause of the worker, which holds only so many commands meanwhile and
    /// drops what the app says of big uploads past them: says it again in full. The
    /// uploads a page cut off, once told of, are said to be told again (the worker keeps
    /// them until then, and a page closed later would have them told twice). Uploads and
    /// files waiting their turn are noted again, only what the app still has stays noted
    /// (`BigUploadCmd::Keep`), and a cancel not answered yet is asked again (one answer is
    /// taken; a second finds the upload gone).
    pub(super) fn renote_big_uploads(&self) {
        // Saying it twice does no harm: what a start finds cut off is new, and comes with
        // its own word to tell (`on_big_uploads_interrupted`), which this waits for again.
        if self.big_uploads.told {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Told));
        }
        if !self.big_uploads.ever_noted() {
            return;
        }
        let mut keep = Vec::new();
        let mut noting: Vec<(Scope, Vec<WaitingFile>)> = Vec::new();
        let mut cancels = Vec::new();
        let mut note = |scope: &Scope, file: WaitingFile| match noting
            .iter_mut()
            .find(|(noted, _)| noted == scope)
        {
            Some((_, files)) => files.push(file),
            None => noting.push((scope.clone(), vec![file])),
        };
        for upload in &self.big_uploads.list {
            keep.push(upload.id);
            if upload.phase == Phase::Queued && upload.noted {
                let file = WaitingFile {
                    upload: upload.id,
                    name: upload.name.clone(),
                    size: upload.size,
                };
                note(&upload.scope, file);
            }
            if upload.phase == Phase::Cancelling {
                cancels.push(upload.id);
            }
        }
        for send in &self.big_uploads.deferred {
            for file in &send.files {
                keep.push(WAITING_FILE + file.id);
                let waiting = WaitingFile {
                    upload: WAITING_FILE + file.id,
                    name: file.chosen.name.clone(),
                    size: file.chosen.size,
                };
                note(&send.scope, waiting);
            }
        }
        keep.extend(self.big_uploads.dispatched.values().flatten().copied());
        for (scope, files) in noting {
            self.note_waiting(&scope, files);
        }
        self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Keep { uploads: keep }));
        for upload in cancels {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }));
        }
    }

    /// Starts the next queued big upload when no other big upload is active on the worker
    /// (concurrency = 1, FIFO in pick order per scope; `H3-1`, `R3-3`).
    pub(super) fn pump_big_uploads(&mut self) {
        if self.big_uploads.list.iter().any(BigUpload::active) {
            return;
        }
        // Strictly FIFO per scope (`R3-3`): do not start a later `Queued` upload in a scope
        // while an earlier `Queued` upload of that same scope is still waiting on a
        // preceding in-memory `SendFiles` run (`wait_for_send.is_some()`).
        let Some(at) = self
            .big_uploads
            .list
            .iter()
            .enumerate()
            .position(|(idx, u)| {
                u.phase == Phase::Queued
                    && u.wait_for_send.is_none()
                    && !self.big_uploads.list[..idx]
                        .iter()
                        .any(|earlier| earlier.scope == u.scope && earlier.phase == Phase::Queued)
            })
        else {
            return;
        };
        let next_phase = self.big_uploads.list[at].first_phase();
        self.big_uploads.list[at].phase = next_phase;
        self.send_big_upload(&self.big_uploads.list[at]);
    }

    /// Called when `MatrixEvent::FilesSent` or `FilesNotSent` settles `send_id`: unblocks
    /// any queued big uploads that followed it in the same mixed batch and pumps the queue.
    pub(super) fn on_big_upload_send_finished(&mut self, send_id: u64) {
        // Files of it that waited behind a big upload are in the send queue now, or were
        // not sent: the worker forgot their notes as waiting. Not for the app to say: at
        // the end of a session the answer comes first, and the worker would have left
        // the session by the time it heard.
        self.big_uploads.dispatched.remove(&send_id);
        let shown = self.big_uploads.settled(send_id);
        let mut unblocked = false;
        for upload in &mut self.big_uploads.list {
            if upload.wait_for_send == Some(send_id) {
                upload.wait_for_send = None;
                unblocked = true;
            }
        }
        if unblocked {
            self.pump_big_uploads();
        }
        if unblocked || shown {
            self.show_big_uploads();
        }
    }

    /// When a queued or failed upload at `removed_at` is removed, re-points any deferred
    /// in-memory followers to an earlier still-running upload in the same scope (if one
    /// exists), flushing them immediately only when no earlier running upload remains
    /// (`R3-4`).
    fn repoint_or_flush_deferred_after(&mut self, removed_at: usize, upload: &BigUpload) {
        if let Some(prev_id) = self.big_uploads.list[..removed_at]
            .iter()
            .rev()
            .find(|earlier| earlier.scope == upload.scope && earlier.running())
            .map(|earlier| earlier.id)
        {
            for item in &mut self.big_uploads.deferred {
                if item.waits_for == Some(upload.id) {
                    item.waits_for = Some(prev_id);
                }
            }
        } else {
            self.flush_deferred_after(upload.id);
        }
    }

    /// Dispatches any deferred in-memory `SendFiles` batch waiting on `upload_id`.
    fn flush_deferred_after(&mut self, upload_id: u64) {
        let mut ready = Vec::new();
        let mut rest = Vec::new();
        for item in std::mem::take(&mut self.big_uploads.deferred) {
            if item.waits_for == Some(upload_id) {
                ready.push(item);
            } else {
                rest.push(item);
            }
        }
        self.big_uploads.deferred = rest;
        for item in ready {
            self.dispatch_deferred_send(item);
        }
    }

    /// Hands an attempt at `upload` to the worker, in its thread if it has one.
    fn send_big_upload(&self, upload: &BigUpload) {
        let start = MatrixCmd::BigUpload(BigUploadCmd::Start {
            upload: upload.id,
            attempt: upload.attempt,
            room_id: upload.scope.0.clone(),
            file: upload.file.clone(),
            caption: upload.caption.clone(),
            reply_to: upload.reply_to.clone(),
            metadata: self.picture_metadata(),
        });
        let command = match &upload.thread_root {
            Some(root) => MatrixCmd::InThread {
                root: root.clone(),
                command: Box::new(start),
            },
            None => start,
        };
        self.send_matrix(command);
    }

    /// How we are named in `room_id`, as our messages there show it.
    fn own_name_in(&self, room_id: &str) -> String {
        let profile = self.own_profile.as_ref();
        profile
            .and_then(|profile| profile.room_names.get(room_id).cloned().flatten())
            .or_else(|| profile.and_then(|profile| profile.display_name.clone()))
            .or_else(|| self.user_id.clone())
            .unwrap_or_else(|| OWN_NAME.to_owned())
    }

    /// What the worker says of a big upload. Only of the attempt the app is waiting
    /// for: anything else is late (an earlier attempt, a cancelled upload, a session
    /// before) and dropped.
    pub(super) fn on_big_upload(&mut self, update: BigUploadUpdate) {
        let Some(at) = self
            .big_uploads
            .list
            .iter()
            .position(|upload| upload.id == update.upload)
        else {
            return;
        };
        let upload = &self.big_uploads.list[at];
        let cancelling = upload.phase == Phase::Cancelling;
        if !cancelling && (upload.attempt != update.attempt || !upload.active()) {
            return;
        }
        // Also of a cancelled one: the notice of the crash takes the place of what is said here.
        if self.worker_crashing && update.state == BigUploadState::Unsure {
            self.unsure_after_crash(true, LAST_MESSAGE);
        }
        let upload = &self.big_uploads.list[at];
        if cancelling {
            // Only the answer to the cancel counts now: what the upload said on its way
            // to it (it was sent, it failed) is said by the answer.
            let name = &upload.name;
            let said = match update.state {
                BigUploadState::Cancelled { sent: true } => {
                    format!("{name}: the file had finished uploading; it was sent")
                }
                BigUploadState::Cancelled { sent: false } => {
                    format!("{name}: upload cancelled, nothing was sent")
                }
                BigUploadState::Unsure => maybe_sent(name),
                BigUploadState::Encrypting
                | BigUploadState::Uploading { .. }
                | BigUploadState::Sent
                | BigUploadState::Failed(_) => return,
            };
            let hand = Hand::Big(upload.id);
            let finished_id = upload.id;
            self.big_uploads.list.remove(at);
            if update.state == (BigUploadState::Cancelled { sent: true }) {
                self.draft_queued(hand);
                self.show_toast(said);
            } else if !self.give_draft_back(hand, &said) {
                // (It had no caption, which else comes back.)
                self.show_toast(said);
            }
            self.flush_deferred_after(finished_id);
            self.pump_big_uploads();
            self.show_big_uploads();
            self.dirty = true;
            return;
        }
        let mut finished_id = None;
        match update.state {
            BigUploadState::Encrypting => self.big_uploads.list[at].phase = Phase::Encrypting,
            BigUploadState::Uploading { sent, total } => {
                self.big_uploads.list[at].phase = Phase::Uploading { sent, total };
            }
            // Its message is in the send queue, and shows as any of ours on its way; its
            // caption is no draft any more.
            BigUploadState::Sent => {
                let upload = self.big_uploads.list.remove(at);
                self.draft_queued(Hand::Big(upload.id));
                finished_id = Some(upload.id);
            }
            // A failed one waits to be tried again, its caption still the stored draft. So does
            // one that may have been sent.
            state @ (BigUploadState::Failed(_) | BigUploadState::Unsure) => {
                let phase = if let BigUploadState::Failed(reason) = state {
                    Phase::Failed(reason)
                } else {
                    Phase::Unsure
                };
                let id = self.big_uploads.list[at].id;
                let room_id = &self.big_uploads.list[at].scope.0;
                if self.rooms.iter().any(|room| &room.id == room_id) {
                    self.big_uploads.list[at].phase = phase;
                } else {
                    // The room is gone: there is no conversation to try again in. The
                    // worker forgets it too, or the next start would tell of it as cut
                    // off.
                    let upload = self.big_uploads.list.remove(at);
                    self.forget_hand(Hand::Big(upload.id));
                    self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Cancel {
                        upload: upload.id,
                    }));
                    self.show_toast(if let Phase::Failed(reason) = phase {
                        format!("{} was not sent: {reason}", upload.name)
                    } else {
                        maybe_sent(&upload.name)
                    });
                }
                finished_id = Some(id);
            }
            // No cancel was asked of this one.
            BigUploadState::Cancelled { .. } => {}
        }
        if let Some(id) = finished_id {
            self.flush_deferred_after(id);
            self.pump_big_uploads();
        }
        self.dirty = true;
        self.show_big_uploads();
    }

    /// The big upload whose stand-in is the message at `index` of those shown.
    fn big_upload_at(&self, index: usize) -> Option<LocalUpload> {
        self.messages().get(index).and_then(|message| message.local)
    }

    /// The selected message is the stand-in of an upload that waits or is on its way: Del
    /// cancels it.
    pub(crate) fn selected_big_upload_running(&self) -> bool {
        self.timeline
            .selected
            .and_then(|index| self.messages().get(index))
            .is_some_and(|message| message.local.is_some() && message.state == SendState::Sending)
    }

    /// Del on the stand-in at `index`: a running upload is cancelled (its stand-in
    /// goes; the worker's answer says whether anything was sent), a waiting deferred file
    /// is removed without stalling subsequent uploads (`uploads N3`), and a failed one is
    /// discarded. One that is with the worker goes if that has not begun to write it into the send
    /// queue, which it says ([`Self::on_file_taken_out`]). In that it is a message on its way, and
    /// deleted as any other. False if it is no stand-in.
    pub(super) fn drop_big_upload_at(&mut self, index: usize) -> bool {
        let Some(local) = self.big_upload_at(index) else {
            return false;
        };
        if local.reading {
            if !self.worker_live() {
                self.show_toast("Not connected; cannot cancel the upload right now");
                return true;
            }
            let Some((read, file)) = self.big_uploads.with_the_worker(local.id) else {
                return true;
            };
            let (send, at, room_id) = (read.send_id, file.at, read.scope.0.clone());
            if let Some(item) = file.message.item.clone() {
                // (The caption went with it, and stays with it.)
                self.big_uploads.read_file_of(send, at, None);
                self.send_matrix(MatrixCmd::Redact {
                    room_id,
                    item,
                    reason: None,
                });
                self.show_big_uploads();
                return true;
            }
            // (Once is enough if the user is impatient.)
            self.big_uploads.told_of(send, Some(at));
            self.big_uploads.asked.push(Asked { send, at, room_id });
            self.send_matrix(MatrixCmd::TakeFileOut { send, at });
            return true;
        }
        if local.waiting {
            let mut removed_name = None;
            let mut emptied_send = None;
            if let Some(group_idx) = self
                .big_uploads
                .deferred
                .iter()
                .position(|group| group.files.iter().any(|f| f.id == local.id))
            {
                let group = &mut self.big_uploads.deferred[group_idx];
                if let Some(file_idx) = group.files.iter().position(|f| f.id == local.id) {
                    let removed = group.files.remove(file_idx);
                    removed_name = Some((removed.id, removed.chosen.name));
                    if group.files.is_empty() {
                        let empty = self.big_uploads.deferred.remove(group_idx);
                        emptied_send = Some(empty.send_id);
                    }
                }
            }
            if let Some((id, name)) = removed_name {
                self.forget_waiting(vec![WAITING_FILE + id]);
                self.file_taken_out(&name, emptied_send, true);
            }
            return true;
        }
        let Some(at) = self.big_uploads.list.iter().position(|u| u.id == local.id) else {
            return true;
        };
        if self.big_uploads.list[at].phase == Phase::Queued {
            // Not started yet: nothing was sent, and its caption comes back. The
            // worker forgets it as waiting.
            let upload = self.big_uploads.list.remove(at);
            self.forget_waiting(vec![upload.id]);
            let said = format!("{}: upload cancelled, nothing was sent", upload.name);
            if !self.give_draft_back(Hand::Big(upload.id), &said) {
                self.show_toast(said);
            }
            self.repoint_or_flush_deferred_after(at, &upload);
            self.pump_big_uploads();
        } else if self.big_uploads.list[at].active() {
            let upload = &mut self.big_uploads.list[at];
            upload.phase = Phase::Cancelling;
            let id = upload.id;
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload: id }));
        } else {
            // A failed one is discarded: its caption comes back, and the worker forgets
            // it (a failed one stays noted as under way until it is put away).
            let upload = self.big_uploads.list.remove(at);
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Cancel {
                upload: upload.id,
            }));
            let said = if upload.phase == Phase::Unsure {
                MAYBE_SENT.to_owned()
            } else {
                format!("{}: discarded, nothing was sent", upload.name)
            };
            self.give_draft_back(Hand::Big(upload.id), &said);
            self.repoint_or_flush_deferred_after(at, &upload);
            self.pump_big_uploads();
        }
        self.show_big_uploads();
        true
    }

    /// The user took out the file `name`, and if it was the last of its send, that is `emptied`:
    /// the caption (held as the draft) comes back. With `tell` off there is nobody to tell of it,
    /// and no conversation for the caption.
    pub(super) fn file_taken_out(&mut self, name: &str, emptied: Option<u64>, tell: bool) {
        let said = format!("{name}: upload cancelled, nothing was sent");
        let hand = emptied.map(Hand::Files);
        if !tell {
            hand.into_iter().for_each(|hand| self.forget_hand(hand));
        } else if !hand.is_some_and(|hand| self.give_draft_back(hand, &said)) {
            self.show_toast(said);
        }
        self.sweep_attachments();
        if let Some(send) = emptied {
            self.on_big_upload_send_finished(send);
        }
        self.show_big_uploads();
    }

    /// The reply key on the stand-in at `index` of a failed upload: it is tried again,
    /// with the file the page still holds. False if it is no stand-in.
    pub(super) fn retry_big_upload_at(&mut self, index: usize) -> bool {
        let Some(local) = self.big_upload_at(index) else {
            return false;
        };
        if local.waiting || local.reading {
            return true;
        }
        let Some(at) = self
            .big_uploads
            .list
            .iter()
            .position(|upload| upload.id == local.id)
        else {
            return true;
        };
        let upload = &mut self.big_uploads.list[at];
        if !matches!(upload.phase, Phase::Failed(_) | Phase::Unsure) {
            return true;
        }
        upload.attempt += 1;
        upload.wait_for_send = None;
        upload.phase = Phase::Queued;
        self.pump_big_uploads();
        self.show_big_uploads();
        true
    }

    /// At the start of a session: files that a closed or killed page, or the end of the
    /// terminal app, cut off, never sent, and how many more there were. Those that are back in
    /// the composer after a restart of the connection, or went just before it, are none of
    /// them. Told once the rooms are listed, so that the room has its name.
    pub(super) fn on_big_uploads_interrupted(
        &mut self,
        interrupted: Vec<Interrupted>,
        more: usize,
    ) {
        let any = !interrupted.is_empty() || more > 0;
        let (interrupted, more) = self.big_uploads.only_lost(interrupted, more);
        self.big_uploads.interrupted = interrupted;
        self.big_uploads.interrupted_more = more;
        if any && self.big_uploads.interrupted.is_empty() && more == 0 {
            // All of them wait in the composer: nothing to tell, now or at a later start.
            return self.told_interrupted_uploads();
        }
        // Not told yet: until they are, the worker keeps them.
        self.big_uploads.told = false;
        self.tell_interrupted_uploads();
    }

    /// Tells of the uploads that were cut off (see `on_big_uploads_interrupted`), once
    /// there are rooms to name.
    pub(super) fn tell_interrupted_uploads(&mut self) {
        if self.rooms.is_empty() {
            return;
        }
        // What this session found noted has come by now, if it found anything: what is found
        // later is lost, though it may look the same.
        self.big_uploads.not_lost.clear();
        let interrupted = std::mem::take(&mut self.big_uploads.interrupted);
        let (unsure, interrupted): (Vec<_>, Vec<_>) =
            interrupted.into_iter().partition(|cut| cut.maybe_sent);
        // One at most from each session: their messages go one after the other.
        for cut in &unsure {
            let what = self.told_cut_off(cut);
            self.tell_until_read(&format!(
                "It is not known whether {what} was sent. Look before you attach it again"
            ));
        }
        let more = std::mem::take(&mut self.big_uploads.interrupted_more);
        // Those past what the worker noted count too, though they are not named.
        let total = interrupted.len().saturating_add(more);
        let Some(first) = interrupted.first() else {
            if total > 0 {
                self.show_toast(match total {
                    1 => "A file was not sent (an upload cut off, or waiting its turn). Attach \
                          it again"
                        .to_owned(),
                    n => format!(
                        "{n} files were not sent (uploads cut off, or waiting their turn). \
                         Attach them again"
                    ),
                });
            }
            if total > 0 || !unsure.is_empty() {
                self.told_interrupted_uploads();
            }
            return;
        };
        let what = self.told_cut_off(first);
        // A file that was waiting its turn never started: it did not "not finish".
        let waited = interrupted.iter().filter(|cut| cut.waiting).count();
        // Of those only counted, it is not known whether they started: told as a mix.
        let (started, waited) = if more > 0 {
            (true, true)
        } else {
            (waited < interrupted.len(), waited > 0)
        };
        self.show_toast(match (total, started, waited) {
            (1, true, false) => {
                format!("An upload did not finish and was not sent: {what}. Attach it again")
            }
            (1, _, _) => {
                format!("A file waiting to be sent was not sent: {what}. Attach it again")
            }
            (n, true, false) => format!(
                "{n} uploads did not finish and were not sent, {what} among them. Attach \
                 them again"
            ),
            (n, false, _) => format!(
                "{n} files waiting to be sent were not sent, {what} among them. Attach \
                 them again"
            ),
            (n, true, true) => format!(
                "{n} files were not sent (uploads cut off, or waiting their turn), {what} \
                 among them. Attach them again"
            ),
        });
        self.told_interrupted_uploads();
    }

    /// `cut` for the user: its name and size, and the room it was for.
    fn told_cut_off(&self, cut: &Interrupted) -> String {
        let room = self.rooms.iter().find(|room| room.id == cut.room_id);
        let place = room.map(|room| format!(" in {}", room.name));
        let size = human_size(cut.size);
        format!("{} ({size}){}", cut.name, place.unwrap_or_default())
    }

    /// The user was told of the uploads a page cut off: the worker keeps them no longer
    /// (until now, a page closed before this has them told at the next start).
    fn told_interrupted_uploads(&mut self) {
        self.big_uploads.told = true;
        self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Told));
    }

    /// A room is gone from the list: its uploads stop, and nothing of them is sent. The
    /// worker is told of the failed ones too, so that it forgets them as under way.
    pub(super) fn forget_big_uploads(&mut self, room_id: &str) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.big_uploads.list)
            .into_iter()
            .partition(|upload| upload.scope.0 == room_id);
        self.big_uploads.list = kept;
        let (gone_sends, kept_sends): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.big_uploads.deferred)
                .into_iter()
                .partition(|send| send.scope.0 == room_id);
        self.big_uploads.deferred = kept_sends;
        self.big_uploads
            .read_now
            .retain(|send| send.scope.0 != room_id);
        self.big_uploads
            .asked
            .retain(|asked| asked.room_id != room_id);
        for send in gone_sends {
            self.forget_waiting_files(&send);
            self.forget_hand(Hand::Files(send.send_id));
        }
        for upload in gone {
            self.forget_hand(Hand::Big(upload.id));
            // One being cancelled was asked already.
            if upload.phase != Phase::Cancelling {
                self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Cancel {
                    upload: upload.id,
                }));
            }
        }
        self.pump_big_uploads();
    }

    /// Big uploads on their way, for the status line's bar: the room each goes to (its
    /// index), and bytes sent and in all where it is uploading.
    pub(super) fn big_upload_progress(
        &self,
    ) -> impl Iterator<Item = (Option<usize>, Option<(u64, u64)>)> {
        self.big_uploads.list.iter().filter_map(|upload| {
            let room = self.rooms.iter().position(|room| room.id == upload.scope.0);
            match upload.phase {
                Phase::Queued | Phase::Encrypting => Some((room, None)),
                Phase::Uploading { sent, total } => Some((room, Some((sent, total)))),
                Phase::Failed(_) | Phase::Unsure | Phase::Cancelling => None,
            }
        })
    }

    /// The stand-ins of the open conversation, in exact pick order (both `BigUpload`s and
    /// deferred in-memory files waiting behind them; `uploads N3`).
    fn big_upload_messages(&self) -> Vec<Message> {
        let Some(scope) = self.attach_scope() else {
            return Vec::new();
        };
        let mut ordered: Vec<(u64, Message)> = self
            .big_uploads
            .list
            .iter()
            .filter(|upload| upload.scope == scope && upload.phase != Phase::Cancelling)
            .map(|upload| (upload.order, upload.message()))
            .chain(
                self.big_uploads
                    .deferred
                    .iter()
                    .filter(|send| send.scope == scope)
                    .flat_map(|send| send.messages(false)),
            )
            .chain(
                self.big_uploads
                    .read_now
                    .iter()
                    .filter(|send| send.shown && send.scope == scope)
                    .flat_map(|send| &send.files)
                    .map(|file| (file.order, file.message.clone())),
            )
            .collect();
        ordered.sort_by_key(|(order, _)| *order);
        ordered.into_iter().map(|(_, message)| message).collect()
    }

    /// An update of the open conversation's messages (`messages`), with the stand-ins
    /// of its big uploads at the end: not in a slice around an older message (`detached`),
    /// whose end is not the conversation's. A file that is among the messages by now needs none
    /// any more. Stand-ins left in other rooms' messages go.
    pub(super) fn with_big_uploads(
        &mut self,
        mut messages: Vec<Message>,
        detached: bool,
    ) -> Vec<Message> {
        self.strip_other_rooms();
        messages.retain(|message| message.local.is_none());
        if !detached {
            if let Some(scope) = self.attach_scope() {
                self.big_uploads.are_there(&scope, &messages);
            }
            messages.extend(self.big_upload_messages());
        }
        messages
    }

    /// Messages of ours are with the server: the number that each had in the send queue, and what
    /// the server calls it. The conversation may show one already whose stand-in is still there.
    pub(super) fn files_went(&mut self, went: &[(String, String)]) {
        let mut any = false;
        for (number, event_id) in went {
            any |= self.big_uploads.went(number, event_id);
        }
        if any {
            self.show_big_uploads();
        }
    }

    /// For the tests: every send that is with the worker has been there for a second.
    #[cfg(test)]
    pub(crate) fn a_second_passes(&mut self) {
        for read in &mut self.big_uploads.read_now {
            read.since -= SHOWN_AFTER;
        }
        self.files_out_tick();
    }

    /// The time goes on: a file that is on its way for long is shown.
    pub(super) fn files_out_tick(&mut self) {
        if self.big_uploads.beat() {
            self.show_big_uploads();
            self.dirty = true;
        }
    }

    /// Shows the big uploads as they are now: their stand-ins at the end of the open
    /// conversation, the selection and a reply staying on their messages.
    pub(super) fn show_big_uploads(&mut self) {
        self.strip_other_rooms();
        let Some(room) = self.room() else {
            return;
        };
        let shown = room.messages.iter().any(|message| message.local.is_some());
        let scope = self.attach_scope();
        let wanted = !self.timeline.detached
            && (self.big_uploads.list.iter().any(|upload| {
                upload.phase != Phase::Cancelling && Some(&upload.scope) == scope.as_ref()
            }) || self
                .big_uploads
                .deferred
                .iter()
                .map(|send| &send.scope)
                .chain(
                    self.big_uploads
                        .read_now
                        .iter()
                        .filter(|send| send.shown)
                        .map(|send| &send.scope),
                )
                .any(|waits| Some(waits) == scope.as_ref()));
        if !shown && !wanted {
            return;
        }
        let messages = room.messages.clone();
        let messages = self.with_big_uploads(messages, self.timeline.detached);
        self.apply_timeline(messages, true);
    }

    /// Stand-ins kept in the messages of rooms that are not open go: they are shown
    /// afresh when the room opens again.
    fn strip_other_rooms(&mut self) {
        let open = self.open_index();
        for (index, room) in self.rooms.iter_mut().enumerate() {
            if Some(index) != open && room.messages.iter().any(|m| m.local.is_some()) {
                room.messages.retain(|message| message.local.is_none());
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
