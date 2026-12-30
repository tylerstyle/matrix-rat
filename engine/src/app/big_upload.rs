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

mod still_noted;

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
            let room = self.big_uploads.list.remove(at).scope.0;
            if update.state != (BigUploadState::Cancelled { sent: false }) {
                self.queued.went_over(&room);
            }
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
                self.queued.went_over(&upload.scope.0);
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
mod tests {
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::files::Picked;
    use crate::input::{InputEvent, KeyCode, KeyEvent, KeyModifiers};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::model::{ItemRef, Room, RoomKind};
    use crate::platform::Platform;

    fn key(app: &mut App, code: KeyCode) {
        app.on_event(InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            key(app, KeyCode::Char(c));
        }
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    /// In the browser, connected, with two rooms (the first encrypted, open).
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        app.set_platform(Platform::Browser);
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        app.user_id = Some("@me:example.org".into());
        let mut secret = Room::new("!a", "Alpha", RoomKind::Room);
        secret.encrypted = true;
        let mut open = Room::new("!b", "Beta", RoomKind::Room);
        open.encrypted = false;
        app.rooms = vec![secret, open];
        app.active = 0;
        (app, commands)
    }

    fn commands(receiver: &mut UnboundedReceiver<MatrixCmd>) -> Vec<MatrixCmd> {
        std::iter::from_fn(|| receiver.try_recv().ok()).collect()
    }

    /// A big file the page holds (its bytes are few: only its kind matters here).
    fn big(name: &str) -> Picked {
        Picked::Read(Source::Picked(PickedFile::from_bytes(
            name,
            "video/mp4",
            vec![7; 1000],
        )))
    }

    fn small(name: &str) -> Picked {
        Picked::Read(Source::Bytes {
            name: name.to_owned(),
            mime: String::new(),
            data: b"notes".as_slice().into(),
            video: None,
            small: None,
        })
    }

    /// The starts among `sent`: upload, attempt, room, thread root, caption, reply.
    type Start = (u64, u32, String, Option<String>, bool, Option<String>);

    fn starts(sent: &[MatrixCmd]) -> Vec<Start> {
        sent.iter()
            .filter_map(|command| {
                let (root, command) = match command {
                    MatrixCmd::InThread { root, command } => (Some(root.clone()), &**command),
                    other => (None, other),
                };
                match command {
                    MatrixCmd::BigUpload(BigUploadCmd::Start {
                        upload,
                        attempt,
                        room_id,
                        caption,
                        reply_to,
                        ..
                    }) => Some((
                        *upload,
                        *attempt,
                        room_id.clone(),
                        root,
                        caption.is_some(),
                        reply_to.clone(),
                    )),
                    _ => None,
                }
            })
            .collect()
    }

    fn cancels(sent: &[MatrixCmd]) -> Vec<u64> {
        sent.iter()
            .filter_map(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Cancel { upload }) => Some(*upload),
                _ => None,
            })
            .collect()
    }

    fn update(upload: u64, attempt: u32, state: BigUploadState) -> MatrixEvent {
        MatrixEvent::BigUpload(BigUploadUpdate {
            upload,
            attempt,
            state,
        })
    }

    /// The stand-in shown for `upload`, if it is shown.
    fn stand_in(app: &App, upload: u64) -> Option<&Message> {
        app.messages().iter().find(|message| {
            message
                .local
                .is_some_and(|local| !local.waiting && !local.reading && local.id == upload)
        })
    }

    /// The `"◌ waiting"` stand-in shown for a deferred in-memory file, if it is shown.
    fn waiting_stand_in(app: &App, id: u64) -> Option<&Message> {
        app.messages().iter().find(|message| {
            message
                .local
                .is_some_and(|local| local.waiting && local.id == id)
        })
    }

    fn label(app: &App, upload: u64) -> String {
        let message = stand_in(app, upload).expect("its stand-in");
        match message.state {
            SendState::Failed => message.failed_label(),
            SendState::Sending | SendState::Sent => message.sending_label(),
        }
    }

    fn timeline(app: &mut App, messages: Vec<Message>) {
        let generation = app.generation;
        let room_id = app.room_id().unwrap();
        app.on_matrix(MatrixEvent::Timeline {
            room_id,
            generation,
            messages,
            reached_start: true,
            detached: None,
        });
    }

    fn remote(id: &str) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "ann".to_owned(),
            body: "hello".to_owned(),
            ..Message::default()
        }
    }

    /// Enter with a big file waiting starts its upload on its own, around the send
    /// queue: the caption goes with it, it shows at the end of the conversation as
    /// "encrypting…" (an encrypted room), then "uploading 45%", and once its message is
    /// in the queue its stand-in goes.
    #[test]
    fn a_big_file_goes_its_own_way_and_shows_how_far_it_is() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("holiday.mp4")]);
        assert_eq!(app.attachments().len(), 1, "{}", toast(&app));
        type_text(&mut app, "our holiday");
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert_eq!(starts(&sent), [(1, 1, "!a".to_owned(), None, true, None)]);
        assert!(
            !sent
                .iter()
                .any(|command| matches!(command, MatrixCmd::SendFiles { .. })),
            "nothing for the send queue"
        );
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
        assert!(app.sends_out(), "leaving the page now would lose it");

        let last = app.messages().last().unwrap();
        assert_eq!(
            last.local,
            Some(LocalUpload {
                id: 1,
                encrypting: true,
                waiting: false,
                reading: false,
                unsure: false,
            })
        );
        // As the timeline shows a video of ours (its icon is two cells wide).
        assert!(last.own, "{last:?}");
        assert!(
            last.body.starts_with("🎞  holiday.mp4 · 1.0 kB"),
            "{}",
            last.body
        );
        assert!(last.body.ends_with("\nour holiday"), "{}", last.body);
        assert_eq!(label(&app, 1), "◌ encrypting…");

        app.on_matrix(update(1, 1, BigUploadState::Encrypting));
        app.on_matrix(update(
            1,
            1,
            BigUploadState::Uploading {
                sent: 45,
                total: 100,
            },
        ));
        assert_eq!(label(&app, 1), "◌ uploading 45%");
        // The status line's bar counts it.
        assert!(matches!(
            app.upload_progress(),
            Some((crate::app::UploadBar::Percent(45), Some(0)))
        ));
        // Messages coming meanwhile keep it at the end.
        timeline(&mut app, vec![remote("one"), remote("two")]);
        assert_eq!(app.messages().len(), 3);
        assert_eq!(app.messages()[2].local.map(|local| local.id), Some(1));

        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert!(stand_in(&app, 1).is_none());
        assert!(!app.sends_out());
        assert!(app.upload_progress().is_none());
    }

    /// The drafts the app asked the worker to store, as "room=text".
    fn draft_saves(sent: &[MatrixCmd]) -> Vec<String> {
        sent.iter()
            .filter_map(|command| match command {
                MatrixCmd::SaveDraft { room_id, text, .. } => Some(format!("{room_id}={text}")),
                _ => None,
            })
            .collect()
    }

    /// A big file's caption is stored as the draft when it is sent, and stays so
    /// until the file's message is in the send queue, so a page closed or reloaded
    /// meanwhile loses the file but not the text. Cancelled or discarded, it comes back
    /// into the composer. Before, it was removed from the store at once.
    #[test]
    fn a_big_files_caption_stays_the_draft_until_its_message_is_queued() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        commands(&mut receiver);
        app.on_files(vec![big("holiday.mp4")]);
        type_text(&mut app, "our holiday");
        key(&mut app, KeyCode::Enter);
        assert!(app.composer.is_empty());
        let sent = commands(&mut receiver);
        assert_eq!(draft_saves(&sent), ["!a=our holiday"]);
        // Typing pauses, the page hides: the stored caption stays.
        app.save_idle_draft(std::time::Duration::ZERO);
        app.flush_draft();
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        // A failure keeps it, to be tried again.
        app.on_matrix(update(1, 1, BigUploadState::Failed("refused".to_owned())));
        app.flush_draft();
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        let at = app.messages().len() - 1;
        assert!(app.retry_big_upload_at(at));
        commands(&mut receiver);
        app.on_matrix(update(1, 2, BigUploadState::Sent));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);

        // Cancelled before it was sent: the caption is back in the composer.
        app.on_files(vec![big("other.mp4")]);
        type_text(&mut app, "the other one");
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        let at = app.messages().len() - 1;
        assert!(app.drop_big_upload_at(at));
        app.on_matrix(update(2, 1, BigUploadState::Cancelled { sent: false }));
        assert_eq!(app.composer.text(), "the other one");
        assert!(
            toast(&app).contains("the text is back in the composer"),
            "{}",
            toast(&app)
        );

        // Failed, then discarded: the same.
        app.composer.take();
        app.save_draft();
        app.on_files(vec![big("third.mp4")]);
        type_text(&mut app, "a third");
        key(&mut app, KeyCode::Enter);
        app.on_matrix(update(3, 1, BigUploadState::Failed("refused".to_owned())));
        let at = app.messages().len() - 1;
        assert!(app.drop_big_upload_at(at));
        assert_eq!(app.composer.text(), "a third");
    }

    /// The session, or the worker, ended as the message about a big file was being handed to the
    /// send queue: neither that it was sent nor that it was not is true.
    #[test]
    fn a_big_file_that_may_have_been_sent_says_so() {
        const UNSURE: &str = "It is not known whether this was sent. Look before you send it again";
        let with_a_film = || {
            let (mut app, receiver) = connected();
            timeline(&mut app, vec![remote("one")]);
            app.on_files(vec![big("film.mp4")]);
            type_text(&mut app, "our film");
            key(&mut app, KeyCode::Enter);
            (app, receiver)
        };
        // The session ended; the worker crashed and starts again by itself, or does not.
        for crash in [None, Some(true), Some(false)] {
            let answer = |app: &mut App| {
                if crash.is_some() {
                    app.on_matrix(MatrixEvent::WorkerCrashing);
                }
                app.on_matrix(update(1, 1, BigUploadState::Unsure));
                if let Some(restarts) = crash {
                    app.on_worker_crashed(restarts);
                    let said = "It is not known whether your last message was sent: look before \
                                you send it again";
                    assert!(toast(app).ends_with(said), "{crash:?}: {}", toast(app));
                }
            };
            let (mut app, _receiver) = with_a_film();
            answer(&mut app);
            assert_eq!(label(&app, 1), format!("✕ {UNSURE}"));
            assert!(!app.sends_out(), "the page can be left");

            // The user cancelled it in that moment.
            let (mut app, _receiver) = with_a_film();
            assert!(app.drop_big_upload_at(1));
            answer(&mut app);
            assert!(app.big_uploads.list.is_empty());
            assert_eq!(app.composer.text(), "our film");
            if crash.is_none() {
                let said =
                    "It is not known whether film.mp4 was sent. Look before you send it again";
                assert!(toast(&app).starts_with(said), "{}", toast(&app));
            }
        }

        // It can be tried again, or put away.
        let (mut app, mut receiver) = with_a_film();
        app.on_matrix(update(1, 1, BigUploadState::Unsure));
        commands(&mut receiver);
        assert!(app.retry_big_upload_at(1));
        assert_eq!(starts(&commands(&mut receiver)).len(), 1);
        app.on_matrix(update(1, 2, BigUploadState::Unsure));
        assert!(app.drop_big_upload_at(1));
        assert!(stand_in(&app, 1).is_none());
        assert_eq!(app.composer.text(), "our film");
        assert!(toast(&app).starts_with(UNSURE), "{}", toast(&app));
    }

    /// The `SendFiles` among `sent`: its number.
    fn file_sends(sent: &[MatrixCmd]) -> Vec<u64> {
        sent.iter()
            .filter_map(|command| match command {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .collect()
    }

    /// Files sent while a big upload of the conversation is still on its way wait behind
    /// it; their caption is held as the draft from Enter on, as an in-flight send's is:
    /// the composer is free at once, a page closed (or killed) while they wait keeps
    /// the caption stored, and the store lets it go only once the send queue holds the
    /// files. Before, it was held only once they went, and removed from the store at
    /// Enter: a page closed meanwhile lost it.
    #[test]
    fn a_caption_waiting_behind_a_big_upload_stays_the_draft_until_its_files_are_queued() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_files(vec![small("photo.png")]);
        type_text(&mut app, "the photo");
        key(&mut app, KeyCode::Enter);
        assert!(app.composer.is_empty());
        let sent = commands(&mut receiver);
        assert!(file_sends(&sent).is_empty(), "it waits behind the film");
        assert_eq!(draft_saves(&sent), ["!a=the photo"]);
        // Typing pauses, the page hides or closes: the stored caption stays.
        app.save_idle_draft(std::time::Duration::ZERO);
        app.flush_draft();
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        // The film is in the send queue: the photo goes, and its caption stays stored
        // until the send queue holds it too.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let sent = commands(&mut receiver);
        let send = file_sends(&sent)[0];
        assert_eq!(draft_saves(&sent), Vec::<String>::new());
        app.flush_draft();
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
    }

    /// Files waiting behind a big upload that are taken off (Del on the last of them)
    /// were never sent: their caption comes back into the composer, and stays stored.
    /// Gone on after the upload ahead failed, they are sent; refused there, the caption
    /// comes back the same way. Before, the caption was neither held nor given back.
    #[test]
    fn a_caption_waiting_behind_a_big_upload_comes_back_when_its_files_are_not_sent() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        app.on_files(vec![small("photo.png")]);
        type_text(&mut app, "the photo");
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        let at = app
            .messages()
            .iter()
            .position(|m| m.local.is_some_and(|l| l.waiting))
            .expect("the photo's stand-in");
        app.timeline.selected = Some(at);
        app.perform(Action::Delete);
        assert_eq!(app.composer.text(), "the photo");
        assert!(
            toast(&app).contains("the text is back in the composer"),
            "{}",
            toast(&app)
        );
        app.flush_draft();
        let sent = commands(&mut receiver);
        assert_eq!(draft_saves(&sent), Vec::<String>::new());
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert!(file_sends(&commands(&mut receiver)).is_empty());

        // The upload ahead fails: the next photo goes on; the send queue cannot take it.
        app.composer.take();
        app.save_draft();
        app.on_files(vec![big("second.mp4")]);
        key(&mut app, KeyCode::Enter);
        app.on_files(vec![small("second.png")]);
        type_text(&mut app, "the second");
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(2, 1, BigUploadState::Failed("refused".to_owned())));
        let send = file_sends(&commands(&mut receiver))[0];
        assert!(app.composer.is_empty());
        app.on_matrix(MatrixEvent::FilesNotSent {
            send,
            reason: "No connection".to_owned(),
        });
        assert_eq!(app.composer.text(), "the second");
    }

    /// Texts held as the draft are stored in the order they were written, whatever sent
    /// them: the caption of a big upload above a message sent after it. Before, they were
    /// ordered by what sent them, the message first.
    #[test]
    fn held_texts_are_stored_in_the_order_they_were_written() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        type_text(&mut app, "A");
        key(&mut app, KeyCode::Enter);
        type_text(&mut app, "btw");
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        // The store refuses the draft: it is written again, the caption first.
        app.on_matrix(MatrixEvent::DraftNotSaved {
            room_id: "!a".to_owned(),
            thread: None,
        });
        app.save_idle_draft(std::time::Duration::ZERO);
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nbtw"]);
    }

    /// While the caption of a big upload is held as the draft, what is written meanwhile
    /// in its conversation is stored below it, not instead of it: after a pause in typing,
    /// and when the page hides. A message sent meanwhile is stored with it until the send
    /// queue holds the message, then the caption alone again. Before, anything written
    /// there replaced the caption in the store, and a message sent meanwhile stayed the
    /// stored draft until the upload ended: a page closed meanwhile lost the caption, and
    /// brought the message back, to be sent twice.
    #[test]
    fn what_is_written_beside_a_big_uploads_caption_is_stored_below_it() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        type_text(&mut app, "A");
        key(&mut app, KeyCode::Enter);
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
        type_text(&mut app, "B");
        app.save_idle_draft(std::time::Duration::ZERO);
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nB"]);
        type_text(&mut app, "C");
        app.flush_draft();
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nBC"]);
        // Sent: stored so already, until the send queue holds it.
        key(&mut app, KeyCode::Enter);
        assert!(app.composer.is_empty());
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        app.on_matrix(MatrixEvent::TextQueued(app.drafts.last_send()));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
        // The film is in the send queue too: nothing is held any more.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
    }

    /// The same for the caption of files waiting behind a big upload: what is written
    /// meanwhile is stored below it, and a message sent meanwhile only until the send
    /// queue holds it.
    #[test]
    fn what_is_written_beside_a_waiting_files_caption_is_stored_below_it() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_files(vec![small("photo.png")]);
        type_text(&mut app, "A");
        key(&mut app, KeyCode::Enter);
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
        type_text(&mut app, "btw");
        app.save_idle_draft(std::time::Duration::ZERO);
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A\n\nbtw"]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(draft_saves(&commands(&mut receiver)), Vec::<String>::new());
        app.on_matrix(MatrixEvent::TextQueued(app.drafts.last_send()));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=A"]);
        // The film is in the send queue: the photo goes, its caption stored until the
        // send queue holds it too.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let sent = commands(&mut receiver);
        assert_eq!(draft_saves(&sent), Vec::<String>::new());
        app.on_matrix(MatrixEvent::FilesSent(file_sends(&sent)[0]));
        assert_eq!(draft_saves(&commands(&mut receiver)), ["!a="]);
    }

    /// A draft kept aside for a command, beside a caption that goes with files (small
    /// ones, or a big one): the caption goes alone, the draft kept aside comes back into
    /// the composer, and the store holds both until the send queue holds the files, then
    /// the draft alone. Before, storing the caption before the files went put the draft
    /// kept aside into the composer, and the composer was emptied with the caption: the
    /// draft was gone from both once the files were in the send queue. A caption written
    /// with the `//` escape left the draft kept aside out of the composer.
    #[test]
    fn a_draft_kept_aside_beside_a_caption_of_files_comes_back_once_they_go() {
        for (picked, is_big, caption) in [
            (small("photo.png"), false, "caption"),
            (big("film.mp4"), true, "caption"),
            (small("photo.png"), false, "//caption"),
        ] {
            let (mut app, mut receiver) = connected();
            timeline(&mut app, vec![remote("one")]);
            let scope = app.attach_scope().expect("a conversation is open");
            app.put_aside_above(&scope, "kept", Vec::new());
            app.on_files(vec![picked]);
            app.composer.set_text(caption);
            key(&mut app, KeyCode::Enter);
            assert_eq!(app.composer.text(), "kept", "{caption}: {}", toast(&app));
            let sent = commands(&mut receiver);
            let saves = draft_saves(&sent);
            assert_eq!(saves.last(), Some(&format!("!a={caption}\n\nkept")));
            if is_big {
                app.on_matrix(update(1, 1, BigUploadState::Sent));
            } else {
                app.on_matrix(MatrixEvent::FilesSent(file_sends(&sent)[0]));
            }
            assert_eq!(draft_saves(&commands(&mut receiver)), ["!a=kept"]);
            assert_eq!(app.composer.text(), "kept");
        }
    }

    /// In a room that is not encrypted, small files go through the send queue first with
    /// the caption, and big uploads follow one at a time in pick order once the send
    /// queue confirms the preceding files (`H3-1`, `H3-2`).
    #[test]
    fn small_files_go_through_the_send_queue_and_big_ones_around_it() {
        let (mut app, mut receiver) = connected();
        app.show_room(1);
        commands(&mut receiver);
        app.on_files(vec![small("notes.txt"), big("film.mp4"), big("other.mp4")]);
        assert_eq!(app.attachments().len(), 3, "{}", toast(&app));
        type_text(&mut app, "look");
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        let queued = sent
            .iter()
            .find_map(|command| match command {
                MatrixCmd::SendFiles {
                    send,
                    files,
                    caption,
                    ..
                } => Some((*send, files.len(), caption.is_some())),
                _ => None,
            })
            .expect("the small file for the send queue");
        assert_eq!(queued, (1, 1, true));
        // Neither big upload starts until the preceding small file is handed to the send queue.
        assert!(starts(&sent).is_empty());
        assert_eq!(label(&app, 1), "◌ sending");
        assert_eq!(label(&app, 2), "◌ sending");

        app.on_matrix(MatrixEvent::FilesSent(1));
        let sent = commands(&mut receiver);
        assert_eq!(starts(&sent), [(1, 1, "!b".to_owned(), None, false, None)]);
        assert_eq!(label(&app, 1), "◌ uploading 0%");
        assert_eq!(label(&app, 2), "◌ sending");

        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let sent = commands(&mut receiver);
        assert_eq!(starts(&sent), [(2, 1, "!b".to_owned(), None, false, None)]);
        assert_eq!(label(&app, 2), "◌ uploading 0%");
    }

    /// A file in the page's memory is shown as on its way once that takes longer than a second,
    /// as one on the disk is. One that waited behind a big upload is in the chat already, and
    /// stays there as it goes on, until the message itself is there.
    #[test]
    fn a_small_file_is_shown_while_it_waits_and_until_its_message_is_there() {
        let (mut app, mut receiver) = connected();
        let labels = |app: &App| -> Vec<String> {
            let messages = app.messages().iter();
            messages.map(Message::sending_label).collect()
        };
        app.on_files(vec![small("notes.txt")]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(file_sends(&commands(&mut receiver)), [1]);
        assert!(app.messages().is_empty());
        app.a_second_passes();
        assert_eq!(labels(&app), ["◌ sending"]);
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: 1,
            reason: "notes.txt is too large".to_owned(),
        });
        assert!(app.messages().is_empty());
        app.remove_attachment(0);

        app.on_files(vec![big("film.mp4"), small("notes.txt")]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(labels(&app), ["◌ encrypting…", "◌ waiting"]);
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert_eq!(file_sends(&commands(&mut receiver)), [2]);
        assert_eq!(labels(&app), ["◌ sending"]);
        let number = ItemRef::Transaction("notes".to_owned());
        app.on_matrix(MatrixEvent::FileOfSend {
            send: 2,
            at: 0,
            result: Ok(number.clone()),
        });
        app.on_matrix(MatrixEvent::FilesSent(2));
        assert_eq!(labels(&app), ["◌ sending"]);
        let there = Message {
            item: Some(number),
            ..remote("notes")
        };
        timeline(&mut app, vec![there]);
        assert_eq!(app.messages().len(), 1);
        assert!(app.messages()[0].local.is_none());
    }

    /// A picture whose metadata the worker could not remove waits on its stand-in; tried
    /// again after the setting was turned off it goes as it is. Files that waited behind it
    /// go as the setting is when their turn comes.
    #[test]
    fn an_upload_tried_again_goes_as_the_setting_is_then() {
        use crate::picture_metadata::Metadata;

        let (mut app, mut receiver) = connected();
        let setting = Action::Setting(crate::modal::Setting::RemovePictureMetadata);
        app.perform(setting);
        app.on_files(vec![big("photo.jpg"), small("notes.txt")]);
        commands(&mut receiver);
        key(&mut app, KeyCode::Enter);
        let started = |sent: &[MatrixCmd]| {
            sent.iter().find_map(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Start {
                    metadata, attempt, ..
                }) => Some((*attempt, *metadata)),
                _ => None,
            })
        };
        let sent = commands(&mut receiver);
        assert_eq!(started(&sent), Some((1, Metadata::Remove)));
        let reason = crate::upload::picture_stays(crate::upload::METADATA_STAYS);
        app.on_matrix(update(1, 1, BigUploadState::Failed(reason)));
        let of_send = |sent: &[MatrixCmd]| {
            sent.iter().find_map(|command| match command {
                MatrixCmd::SendFiles { metadata, .. } => Some(*metadata),
                _ => None,
            })
        };
        let mut sent = commands(&mut receiver);
        app.perform(setting);
        let at = (0..app.messages().len())
            .find(|at| app.big_upload_at(*at).is_some())
            .expect("its stand-in");
        assert!(app.retry_big_upload_at(at));
        sent.extend(commands(&mut receiver));
        assert_eq!(started(&sent), Some((2, Metadata::Keep)));
        app.on_matrix(update(1, 2, BigUploadState::Sent));
        // (They go when the upload before them is settled, which a failed one is too.)
        assert_eq!(
            (of_send(&sent), of_send(&commands(&mut receiver))),
            (Some(Metadata::Remove), None)
        );
    }

    /// Files sent before a big one, whose send stopped part-way (the session ended once
    /// the first was in the send queue): that send is settled, and the big file waiting
    /// behind it starts. Before, it waited for an answer that had come already.
    #[test]
    fn a_big_upload_behind_files_whose_send_stopped_part_way_starts() {
        let (mut app, mut receiver) = connected();
        app.show_room(1);
        commands(&mut receiver);
        app.on_files(vec![small("notes.txt"), small("more.txt"), big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert!(starts(&sent).is_empty());
        let send = sent
            .iter()
            .find_map(|command| match command {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .expect("the small files for the send queue");
        app.on_matrix(MatrixEvent::FilesPartlySent {
            send,
            from: 1,
            reason: "The connection stopped before it was sent".to_owned(),
        });
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(1, 1, "!b".to_owned(), None, false, None)]
        );
    }

    #[test]
    fn ten_picked_uploads_run_one_at_a_time_in_pick_order() {
        let (mut app, mut receiver) = connected();
        let files: Vec<Picked> = (1..=10)
            .map(|n| big(&format!("photo-{n:02}.jpg")))
            .collect();
        app.on_files(files);
        assert_eq!(app.attachments().len(), 10, "{}", toast(&app));
        key(&mut app, KeyCode::Enter);

        // Only the very first Picked file starts immediately; the other 9 stay queued.
        let initial = commands(&mut receiver);
        assert_eq!(
            starts(&initial),
            [(1, 1, "!a".to_owned(), None, false, None)]
        );
        for id in 2..=10u64 {
            assert!(stand_in(&app, id).is_some(), "missing stand-in for {id}");
        }

        // Finishing each upload starts exactly the next one in pick order.
        for id in 1..=9u64 {
            app.on_matrix(update(id, 1, BigUploadState::Sent));
            let next = commands(&mut receiver);
            assert_eq!(
                starts(&next),
                [(id + 1, 1, "!a".to_owned(), None, false, None)],
                "upload {} should start right after upload {id}",
                id + 1
            );
        }
        app.on_matrix(update(10, 1, BigUploadState::Sent));
        assert!(starts(&commands(&mut receiver)).is_empty());
        assert!(!app.big_uploads.running());
    }

    #[test]
    fn mixed_batches_preserve_exact_pick_order_across_small_and_spilled_files() {
        let (mut app, mut receiver) = connected();
        // Order: big("first.mp4"), small("second.txt"), big("third.mp4")
        app.on_files(vec![
            big("first.mp4"),
            small("second.txt"),
            big("third.mp4"),
        ]);
        type_text(&mut app, "story");
        key(&mut app, KeyCode::Enter);

        // Step 1: only first.mp4 (id=1, with caption) starts; second.txt and third.mp4 wait.
        let step1 = commands(&mut receiver);
        assert_eq!(starts(&step1), [(1, 1, "!a".to_owned(), None, true, None)]);
        assert!(
            !step1
                .iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SendFiles { .. })),
            "small file picked after big file must not jump ahead"
        );

        // Step 2: once first.mp4 finishes, second.txt goes through SendFiles while third.mp4 waits.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let step2 = commands(&mut receiver);
        let send_id = step2
            .iter()
            .find_map(|cmd| match cmd {
                MatrixCmd::SendFiles {
                    send,
                    files,
                    caption,
                    ..
                } => {
                    assert_eq!(files.len(), 1);
                    assert!(caption.is_none());
                    Some(*send)
                }
                _ => None,
            })
            .expect("second.txt dispatched after first.mp4 finished");
        assert!(
            starts(&step2).is_empty(),
            "third.mp4 must wait for second.txt"
        );

        // Step 3: once SendFiles confirms second.txt, third.mp4 (id=2) starts.
        app.on_matrix(MatrixEvent::FilesSent(send_id));
        let step3 = commands(&mut receiver);
        assert_eq!(starts(&step3), [(2, 1, "!a".to_owned(), None, false, None)]);
    }

    /// A reply goes with the big file when it is the first; text written while it
    /// uploads goes out at once.
    #[test]
    fn text_written_meanwhile_goes_out_at_once() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("one")]);
        app.timeline.selected = Some(0);
        app.perform(Action::Reply);
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert_eq!(
            starts(&sent),
            [(1, 1, "!a".to_owned(), None, false, Some("$one".to_owned()))]
        );
        type_text(&mut app, "it is on its way");
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert!(
            sent.iter()
                .any(|command| matches!(command, MatrixCmd::Send { .. })),
            "{sent:?}"
        );
        assert!(stand_in(&app, 1).is_some());
    }

    /// A failed upload waits on its stand-in, saying why and what a reload does; the
    /// reply key tries it again (a new attempt, with the same file), and what the first
    /// attempt says late is dropped. Del discards a failed one.
    #[test]
    fn a_failed_upload_is_tried_again_or_discarded() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        let file = |sent: &[MatrixCmd]| {
            sent.iter().find_map(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Start { file, .. }) => Some(file.clone()),
                _ => None,
            })
        };
        let first = file(&commands(&mut receiver)).expect("a start");
        app.on_matrix(update(
            1,
            1,
            BigUploadState::Failed("too large for the server".into()),
        ));
        assert_eq!(
            label(&app, 1),
            "✕ not sent: too large for the server; try again while this page is open; \
             after a reload, attach the file again"
        );
        assert!(
            !app.sends_out(),
            "nothing is lost by leaving now but the file"
        );
        assert!(app.upload_progress().is_none());

        let at = app.messages().len() - 1;
        app.timeline.selected = Some(at);
        assert!(app.selected_failed());
        app.perform(Action::Reply);
        let sent = commands(&mut receiver);
        assert_eq!(starts(&sent), [(1, 2, "!a".to_owned(), None, false, None)]);
        // The same file the page holds: nothing is picked again.
        assert_eq!(file(&sent), Some(first));
        assert_eq!(label(&app, 1), "◌ encrypting…");
        // The first attempt's late words change nothing.
        app.on_matrix(update(1, 1, BigUploadState::Failed("late".into())));
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert_eq!(label(&app, 1), "◌ encrypting…");
        // Failed again, then discarded: gone, and the worker is told, so that it no
        // longer has it as under way (the next start would tell of it as cut off).
        app.on_matrix(update(
            1,
            2,
            BigUploadState::Failed("the server could not be reached".into()),
        ));
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::Delete);
        assert!(stand_in(&app, 1).is_none());
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
    }

    /// Del on a running upload's stand-in cancels it: the stand-in goes at once, the
    /// worker stops the upload and answers that nothing was sent, which is said then;
    /// what it says of the upload in between is dropped.
    #[test]
    fn a_running_upload_is_cancelled_and_nothing_is_sent() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(
            1,
            1,
            BigUploadState::Uploading {
                sent: 10,
                total: 100,
            },
        ));
        app.timeline.selected = Some(app.messages().len() - 1);
        assert!(app.selected_big_upload_running());
        app.perform(Action::Delete);
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
        assert!(stand_in(&app, 1).is_none());
        assert!(!app.sends_out());
        assert!(app.upload_progress().is_none());
        assert!(
            !toast(&app).contains("nothing was sent"),
            "said before the worker answers"
        );
        app.on_matrix(update(
            1,
            1,
            BigUploadState::Uploading {
                sent: 20,
                total: 100,
            },
        ));
        assert!(stand_in(&app, 1).is_none());
        app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
        assert_eq!(toast(&app), "film.mp4: upload cancelled, nothing was sent");
        assert_eq!(
            format!("{:?}", app.big_uploads),
            "BigUploads { list: [], deferred: [], read_now: 0, asked: 0, not_lost: 0, next: 1, \
             interrupted: 0 }"
        );
    }

    /// A cancel that crossed the end of the upload (its message was in the send queue
    /// already, and goes out) never says that nothing was sent: the worker's answer
    /// says it was, and so does the app.
    #[test]
    fn a_cancel_too_late_to_stop_the_file_says_it_was_sent() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::Delete);
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
        // The worker's news that it went, sent before the cancel reached it.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert!(!toast(&app).contains("nothing was sent"), "{}", toast(&app));
        app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: true }));
        assert_eq!(
            toast(&app),
            "film.mp4: the file had finished uploading; it was sent"
        );
        assert!(stand_in(&app, 1).is_none());
        assert!(!app.big_uploads.running());
        // A late word of it changes nothing.
        app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
        assert_eq!(
            toast(&app),
            "film.mp4: the file had finished uploading; it was sent"
        );
    }

    /// The message menu of a stand-in offers only what can be done with it.
    #[test]
    fn a_stand_ins_menu_offers_cancel_or_try_again() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        let facts = crate::menu::MessageFacts {
            connected: true,
            ..Default::default()
        };
        let labels = |app: &App| {
            let message = app.messages().last().unwrap();
            crate::menu::message_items(message, facts, &app.keymap)
                .into_iter()
                .map(|item| item.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&app), ["Cancel upload"]);
        app.on_matrix(update(1, 1, BigUploadState::Failed("x".into())));
        assert_eq!(labels(&app), ["Try sending again", "Discard"]);
    }

    /// A stand-in shows in its own conversation only: a thread's in the thread (its
    /// start goes there), a room's in the room; in another room nothing of it shows,
    /// and its bar leads back to its room.
    #[test]
    fn a_stand_in_shows_in_its_own_conversation_only() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        assert!(stand_in(&app, 1).is_some());
        app.show_room(1);
        timeline(&mut app, vec![remote("other")]);
        assert!(stand_in(&app, 1).is_none());
        assert!(app.rooms[0].messages.iter().all(|m| m.local.is_none()));
        assert!(matches!(app.upload_progress(), Some((_, Some(0)))));
        app.click_status_upload();
        assert_eq!(app.open_index(), Some(0));
        assert!(
            stand_in(&app, 1).is_some(),
            "shown before the room's timeline comes"
        );
        timeline(&mut app, vec![remote("one")]);
        assert!(stand_in(&app, 1).is_some());
        // A detached slice around an older message is not the conversation's end.
        let generation = app.generation;
        app.on_matrix(MatrixEvent::Timeline {
            room_id: "!a".into(),
            generation,
            messages: vec![remote("old")],
            reached_start: false,
            detached: Some(crate::matrix::DetachedTimeline {
                target_event: "$old".into(),
                thread_root: None,
                reached_end: false,
            }),
        });
        assert!(stand_in(&app, 1).is_none());
    }

    /// Alpha replaced by Beta, which is joined: Alpha is left out of the list unless it
    /// is open or something keeps it.
    fn replaced() -> MatrixEvent {
        use crate::matrix::{RoomCategory, RoomSummary};
        use crate::replaced::Lineage;

        let summary = |id: &str, name: &str, encrypted: bool, lineage: Lineage| RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
            category: RoomCategory::Room,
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
            encrypted,
            call_participants: 0,
            lineage,
        };
        MatrixEvent::Rooms(vec![
            summary(
                "!a",
                "Alpha",
                true,
                Lineage {
                    tombstoned: true,
                    successor: Some("!b".to_owned()),
                    ..Lineage::default()
                },
            ),
            summary(
                "!b",
                "Beta",
                false,
                Lineage {
                    predecessor: Some("!a".to_owned()),
                    ..Lineage::default()
                },
            ),
        ])
    }

    fn listed(app: &App, room_id: &str) -> bool {
        app.rooms.iter().any(|room| room.id == room_id)
    }

    fn open(app: &mut App, room_id: &str) {
        let at = app.rooms.iter().position(|room| room.id == room_id);
        app.show_room(at.expect("listed"));
    }

    /// A replaced room stays listed while a big upload is on its way there or waits to
    /// be tried again, also with another room open: its bar leads there, and a failure
    /// is kept to be tried again. Once it is sent, the room leaves the list.
    #[test]
    fn a_replaced_room_stays_listed_while_its_big_upload_runs_or_waits() {
        let (mut app, mut receiver) = connected();
        app.on_matrix(replaced());
        assert_eq!(app.room_id().as_deref(), Some("!a"));
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(starts(&commands(&mut receiver)).len(), 1);
        open(&mut app, "!b");
        app.on_tick();
        app.on_matrix(replaced());
        assert!(listed(&app, "!a"), "left out while it uploads");
        assert!(matches!(app.upload_progress(), Some((_, Some(_)))));

        // It fails with another room open: kept, to be tried again.
        app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
        app.on_tick();
        app.on_matrix(replaced());
        assert!(listed(&app, "!a"), "left out with a failed upload");
        assert!(format!("{:?}", app.big_uploads).contains("phase: Failed"));
        assert!(!toast(&app).contains("was not sent"), "{}", toast(&app));

        // Tried again from there; sent with another room open, the room goes.
        open(&mut app, "!a");
        timeline(&mut app, vec![remote("one")]);
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::Reply);
        assert_eq!(starts(&commands(&mut receiver))[0].1, 2);
        open(&mut app, "!b");
        app.on_tick();
        assert!(listed(&app, "!a"));
        app.on_matrix(update(1, 2, BigUploadState::Sent));
        assert!(!listed(&app, "!a"), "listed once sent");
        assert!(app.is_left_out("!a"));
    }

    /// A replaced room's failed big upload discarded, or a running one cancelled (its
    /// answer not in yet), keeps it listed no longer once another room is open.
    #[test]
    fn a_replaced_room_leaves_the_list_once_its_big_upload_is_discarded_or_cancelled() {
        for cancel in [false, true] {
            let (mut app, mut receiver) = connected();
            app.on_matrix(replaced());
            app.on_files(vec![big("film.mp4")]);
            key(&mut app, KeyCode::Enter);
            commands(&mut receiver);
            if !cancel {
                app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
            }
            app.timeline.selected = Some(app.messages().len() - 1);
            app.perform(Action::Delete);
            assert_eq!(cancels(&commands(&mut receiver)), [1]);
            assert!(stand_in(&app, 1).is_none());
            open(&mut app, "!b");
            app.on_tick();
            assert!(!listed(&app, "!a"), "cancel: {cancel}");
        }
    }

    /// Logging out forgets the uploads (the worker stops them); an answer from before
    /// is never taken for one of the next session.
    #[test]
    fn a_logout_forgets_the_uploads_and_their_late_answers() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.reset_session();
        assert!(!app.big_uploads.running());
        app.on_matrix(update(1, 1, BigUploadState::Failed("late".into())));
        assert!(!app.big_uploads.running());
        assert_eq!(app.big_uploads.next, 1, "numbers are not used again");
    }

    /// A room that is left takes its uploads with it: they stop, and nothing is sent.
    #[test]
    fn a_room_that_is_gone_stops_its_uploads() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.forget_big_uploads("!a");
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
        assert!(!app.big_uploads.running());
    }

    /// A failed upload that goes with its room, or that fails once its room is gone, is
    /// put away in the worker too: else the worker keeps it as under way, and the next
    /// start tells of it as cut off.
    #[test]
    fn a_failed_upload_gone_with_its_room_is_put_away_in_the_worker_too() {
        // Failed, then its room is left.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
        commands(&mut receiver);
        app.forget_big_uploads("!a");
        assert_eq!(cancels(&commands(&mut receiver)), [1]);

        // Failing once its room is gone.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("film.mp4")]);
        key(&mut app, KeyCode::Enter);
        open(&mut app, "!b");
        app.rooms.remove(0);
        app.active = 0;
        commands(&mut receiver);
        app.on_matrix(update(1, 1, BigUploadState::Failed("no".into())));
        assert!(
            toast(&app).contains("film.mp4 was not sent"),
            "{}",
            toast(&app)
        );
        assert_eq!(cancels(&commands(&mut receiver)), [1]);
        assert!(!app.big_uploads.running());
    }

    /// Nothing of the user's in the app's `Debug`: no name, no caption, no room.
    #[test]
    fn big_uploads_print_nothing_private() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("secret-holiday.mp4")]);
        type_text(&mut app, "secret caption");
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(1, 1, BigUploadState::Failed("secret reason".into())));
        let shown = format!("{:?}", app.big_uploads);
        assert!(
            !shown.contains("secret") && !shown.contains("!a"),
            "{shown}"
        );
        assert!(shown.contains("Failed"), "{shown}");
    }

    /// agy's M1: a stand-in is dated by the day its upload started, as the messages
    /// around it are by theirs. Beside one of the same day it gets no day line of its
    /// own (nor a header of its own after one of ours), and once the day is over both
    /// are dated, under one day line.
    #[test]
    fn a_stand_in_shares_its_day_with_the_messages_beside_it_and_moves_on_with_them() {
        let today = jiff::civil::date(2026, 12, 16);
        let (mut app, _commands) = connected();
        app.date_clock = crate::dates::Clock::Fixed(today);
        app.on_tick();
        let mut earlier = remote("one");
        earlier.time = "09:00".to_owned();
        earlier.date = Some(today);
        earlier.day = "Today".to_owned();
        timeline(&mut app, vec![earlier]);
        app.on_files(vec![big("holiday.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(stand_in(&app, 1).and_then(|m| m.date), Some(today));
        let screen = |app: &mut App| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
            terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
            format!("{}", terminal.backend())
        };
        let lines = |shown: &str, label: &str| {
            shown
                .lines()
                .filter(|line| line.contains(&format!("─ {label} ─")))
                .count()
        };
        let shown = screen(&mut app);
        assert_eq!(lines(&shown, "Today"), 1, "{shown}");
        app.date_clock = crate::dates::Clock::Fixed(today.tomorrow().unwrap());
        app.on_tick();
        let shown = screen(&mut app);
        assert_eq!(lines(&shown, "Today"), 0, "{shown}");
        assert_eq!(lines(&shown, "Yesterday"), 1, "{shown}");
        // Both headers, ann's and ours, with the date.
        assert_eq!(shown.matches(" - 16 Dec").count(), 2, "{shown}");
    }

    /// Discriminates `uploads N1` (Medium): a room-scope deferred in-memory send must keep
    /// its room scope (bare `MatrixCmd::SendFiles`, NEVER wrapped in `InThread`) even if
    /// the user opens a thread while the preceding big upload is running; and a thread-scope
    /// deferred send keeps its original thread even after the user closes the thread.
    #[test]
    fn deferred_in_memory_send_keeps_original_scope_when_thread_changes() {
        let (mut app, mut receiver) = connected();
        timeline(&mut app, vec![remote("root")]);
        // 1. Mixed batch in room A's main timeline: big1 -> small1 (deferred).
        app.on_files(vec![big("video.mp4"), small("photo.png")]);
        key(&mut app, KeyCode::Enter);
        let init = commands(&mut receiver);
        assert_eq!(starts(&init), [(1, 1, "!a".to_owned(), None, false, None)]);

        // User opens a thread on `$root` while video.mp4 is still uploading.
        app.open_thread(0);
        assert!(app.thread_open());
        commands(&mut receiver);

        // video.mp4 finishes -> photo.png MUST dispatch as bare SendFiles (NOT InThread).
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let dispatched = commands(&mut receiver);
        assert!(
            dispatched
                .iter()
                .any(|cmd| matches!(cmd, MatrixCmd::SendFiles { room_id, .. } if room_id == "!a")),
            "expected bare SendFiles for room-scope deferred send, got {dispatched:?}"
        );
        assert!(
            !dispatched
                .iter()
                .any(|cmd| matches!(cmd, MatrixCmd::InThread { .. })),
            "room-scope deferred send was wrongly wrapped in InThread: {dispatched:?}"
        );

        // 2. Reverse case: mixed batch picked INSIDE thread `$root`, then user closes thread.
        app.on_files(vec![big("thread-vid.mp4"), small("thread-pic.png")]);
        key(&mut app, KeyCode::Enter);
        let thread_init = commands(&mut receiver);
        assert_eq!(
            starts(&thread_init),
            [(2, 1, "!a".to_owned(), Some("$root".to_owned()), false, None)]
        );
        app.close_thread();
        assert!(!app.thread_open());
        commands(&mut receiver);

        app.on_matrix(update(2, 1, BigUploadState::Sent));
        let thread_dispatched = commands(&mut receiver);
        assert!(
            thread_dispatched.iter().any(|cmd| matches!(
                cmd,
                MatrixCmd::InThread { root, command }
                    if root == "$root" && matches!(command.as_ref(), MatrixCmd::SendFiles { .. })
            )),
            "thread-scope deferred send lost its original thread: {thread_dispatched:?}"
        );
    }

    /// Discriminates `uploads N3`: deferred in-memory files appear as `"◌ waiting"`
    /// stand-ins, `Del` cancels one without stalling a subsequent `Picked` upload, and a
    /// deferred voice note survives `sweep()` and restores as a voice note on `FilesNotSent`.
    #[test]
    fn deferred_files_show_waiting_stand_ins_cancel_cleanly_and_preserve_voice_metadata() {
        let today = jiff::civil::date(2026, 12, 16);
        let (mut app, mut receiver) = connected();
        app.date_clock = crate::dates::Clock::Fixed(today);
        app.on_tick();
        // Part A: big1 -> small1 (deferred) -> big2; verify `"◌ waiting"` stand-in and Del.
        app.on_files(vec![big("first.mp4"), small("mid.png"), big("last.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);

        let mid = waiting_stand_in(&app, 1).expect("deferred file should have a stand-in");
        assert_eq!(mid.sending_label(), "◌ waiting");
        assert_eq!(mid.date, Some(today));
        assert!(mid.body.contains("mid.png"), "{}", mid.body);

        // Select the waiting stand-in and press Del -> removed with toast; last.mp4 is
        // unblocked once first.mp4 settles (never stalls waiting for the cancelled send_id).
        let mid_idx = app
            .messages()
            .iter()
            .position(|m| m.local.is_some_and(|l| l.waiting && l.id == 1))
            .unwrap();
        app.timeline.selected = Some(mid_idx);
        assert!(app.selected_big_upload_running());
        app.perform(Action::Delete);
        assert!(waiting_stand_in(&app, 1).is_none());
        assert!(toast(&app).contains("upload cancelled"), "{}", toast(&app));
        // Finishing first.mp4 now starts last.mp4 directly without sending mid.png.
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let after = commands(&mut receiver);
        assert!(
            !after
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "cancelled deferred file must not be sent"
        );
        assert_eq!(starts(&after), [(2, 1, "!a".to_owned(), None, false, None)]);
        app.on_matrix(update(2, 1, BigUploadState::Sent));
        commands(&mut receiver);

        // Part B: deferred voice note survives `sweep()` and restores with VoiceNote metadata
        // intact if the worker later answers `FilesNotSent`.
        app.on_files(vec![big("lead.mp4")]);
        let scope = app.attach_scope().unwrap();
        let voice = crate::app::voice::VoiceNote::from_bytes(
            b"OggS-fake-voice".to_vec(),
            std::time::Duration::from_secs(4),
            vec![100, 400, 700],
        );
        app.attach.add_voice(scope, voice, 15);
        assert_eq!(app.attachments().len(), 2);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);

        // Voice metadata MUST still be in `attach.voices` after `sweep()`.
        assert_eq!(
            app.attach.voices.len(),
            1,
            "deferred voice note was dropped by sweep()"
        );
        let voice_stand_in = waiting_stand_in(&app, 2).expect("deferred voice stand-in");
        assert_eq!(voice_stand_in.sending_label(), "◌ waiting");
        assert!(
            voice_stand_in.body.starts_with("🎤 "),
            "{}",
            voice_stand_in.body
        );

        // Lead upload finishes -> voice note dispatches via SendFiles -> worker rejects.
        app.on_matrix(update(3, 1, BigUploadState::Sent));
        let sent = commands(&mut receiver);
        let voice_send_id = sent
            .iter()
            .find_map(|cmd| match cmd {
                MatrixCmd::SendFiles { send, files, .. } => {
                    assert!(
                        files[0].voice.is_some(),
                        "voice metadata missing on dispatch"
                    );
                    Some(*send)
                }
                _ => None,
            })
            .expect("deferred voice note dispatched");
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: voice_send_id,
            reason: "offline".to_owned(),
        });
        assert_eq!(app.attachments().len(), 1);
        assert!(
            app.attach.voice(&app.attachments()[0]).is_some(),
            "restored voice note lost its VoiceNote metadata"
        );
    }

    /// Discriminates `uploads N4`: sending a batch whose tail spilled, followed immediately
    /// by another small photo in the same scope, defers the later photo behind the spilled
    /// upload so all 6 files land in exact order `1..6`.
    #[test]
    fn later_send_does_not_overtake_earlier_spilled_upload_in_same_scope() {
        let (mut app, mut receiver) = connected();
        // Send 1: 3 in-memory photos + 2 spilled photos (4, 5).
        app.on_files(vec![
            small("p1.jpg"),
            small("p2.jpg"),
            small("p3.jpg"),
            big("p4.jpg"),
            big("p5.jpg"),
        ]);
        key(&mut app, KeyCode::Enter);
        let s1 = commands(&mut receiver);
        let send1 = s1
            .iter()
            .find_map(|c| match c {
                MatrixCmd::SendFiles { send, files, .. } => {
                    assert_eq!(files.len(), 3);
                    Some(*send)
                }
                _ => None,
            })
            .expect("initial 3 small files sent");
        assert!(starts(&s1).is_empty());

        // Immediately attach and send a 6th small photo while p4 and p5 are still queued.
        app.on_files(vec![small("p6.jpg")]);
        key(&mut app, KeyCode::Enter);
        let s2 = commands(&mut receiver);
        assert!(
            !s2.iter().any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "p6.jpg overtook spilled p4/p5: {s2:?}"
        );
        assert!(waiting_stand_in(&app, 4).is_some());

        // Settle 1..3 -> p4 starts -> settles -> p5 starts -> settles -> p6 dispatches!
        app.on_matrix(MatrixEvent::FilesSent(send1));
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(1, 1, "!a".to_owned(), None, false, None)]
        );
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let after_p4 = commands(&mut receiver);
        assert_eq!(
            starts(&after_p4),
            [(2, 1, "!a".to_owned(), None, false, None)]
        );
        assert!(
            !after_p4
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "p6 must wait for p5, not dispatch after p4"
        );
        app.on_matrix(update(2, 1, BigUploadState::Sent));
        let after_p5 = commands(&mut receiver);
        assert!(
            after_p5
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { files, .. } if files.len() == 1)),
            "p6 should dispatch right after p5 finishes: {after_p5:?}"
        );
    }

    /// Covers all remaining queue exits (`uploads N7`):
    /// (a) Del on a `Queued` stand-in;
    /// (b) `Failed` and room-gone starting the next upload;
    /// (c) `forget_big_uploads` starting another room's queued upload;
    /// (d) deferred send dispatched on failure or cancel, and dropped when room is gone;
    /// (e) deferred send's `FilesNotSent` unblocking the `Picked` file after it.
    #[test]
    fn big_upload_queue_exits_unblock_next_uploads_and_deferred_sends() {
        // (a) Del on a Queued stand-in removes it cleanly without sending Cancel to worker.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("a1.mp4"), big("a2.mp4"), big("a3.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        let q2_idx = app
            .messages()
            .iter()
            .position(|m| m.local.is_some_and(|l| !l.waiting && l.id == 2))
            .unwrap();
        app.timeline.selected = Some(q2_idx);
        app.perform(Action::Delete);
        assert!(cancels(&commands(&mut receiver)).is_empty());
        assert!(stand_in(&app, 2).is_none());
        assert!(toast(&app).contains("upload cancelled"));
        // Finishing a1 starts a3 (skipping deleted a2).
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(3, 1, "!a".to_owned(), None, false, None)]
        );
        app.on_matrix(update(3, 1, BigUploadState::Sent));
        commands(&mut receiver);

        // (b) Failed upload starts the next queued upload; room-gone failure drops stand-in
        //     and starts the next room's upload.
        app.on_files(vec![big("f1.mp4"), big("f2.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(4, 1, BigUploadState::Failed("network".into())));
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(5, 1, "!a".to_owned(), None, false, None)]
        );
        // Queue an upload in !b while f2 in !a is active, then remove !a and fail f2.
        app.show_room(1);
        commands(&mut receiver);
        app.on_files(vec![big("b1.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert!(starts(&commands(&mut receiver)).is_empty());
        app.rooms.retain(|r| r.id != "!a");
        app.on_matrix(update(5, 1, BigUploadState::Failed("gone".into())));
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(6, 1, "!b".to_owned(), None, false, None)]
        );

        // (c) `forget_big_uploads` on active room starts another room's queued upload.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("ra.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.show_room(1);
        commands(&mut receiver);
        app.on_files(vec![big("rb.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert!(starts(&commands(&mut receiver)).is_empty());
        app.forget_big_uploads("!a");
        let after_forget = commands(&mut receiver);
        assert_eq!(cancels(&after_forget), [1]);
        assert_eq!(
            starts(&after_forget),
            [(2, 1, "!b".to_owned(), None, false, None)]
        );

        // (d) Deferred send dispatched on Failure AND on Cancelled, and dropped when room is gone.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("d1.mp4"), small("d1-after.txt")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(1, 1, BigUploadState::Failed("err".into())));
        assert!(
            commands(&mut receiver)
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "deferred send must dispatch when preceding upload fails"
        );

        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("c1.mp4"), small("c1-after.txt")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.timeline.selected = Some(0);
        app.perform(Action::Delete);
        commands(&mut receiver);
        app.on_matrix(update(1, 1, BigUploadState::Cancelled { sent: false }));
        assert!(
            commands(&mut receiver)
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "deferred send must dispatch when preceding upload cancel completes"
        );

        // Room gone before dispatch: deferred send is dropped (no SendFiles emitted).
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("g1.mp4"), small("g1-after.txt")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.rooms.retain(|r| r.id != "!a");
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        assert!(
            !commands(&mut receiver)
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "deferred send must be dropped when its room is gone"
        );

        // (e) Deferred send's `FilesNotSent` still unblocks the `Picked` file queued after it.
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("e1.mp4"), small("e2.txt"), big("e3.mp4")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let send_id = commands(&mut receiver)
            .iter()
            .find_map(|c| match c {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .expect("e2 dispatched");
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: send_id,
            reason: "disk".to_owned(),
        });
        assert_eq!(
            starts(&commands(&mut receiver)),
            [(2, 1, "!a".to_owned(), None, false, None)],
            "FilesNotSent on deferred send must unblock subsequent Picked upload"
        );
    }

    /// Discriminates `R3-3`: Send 1 = `[V1 (Picked), p2 (in-memory), V3 (Picked)]`, then
    /// while V1 uploads, Send 2 = `[V4 (Picked)]`. When V1 finishes, p2 dispatches and
    /// V4 MUST wait for V3 (strictly FIFO per scope) rather than overtaking V3.
    #[test]
    fn later_send_picked_upload_does_not_overtake_earlier_send_blocked_picked_upload() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("v1.mp4"), small("p2.png"), big("v3.mp4")]);
        key(&mut app, KeyCode::Enter);
        let first_starts = starts(&commands(&mut receiver));
        assert_eq!(first_starts.len(), 1);
        let v1_id = first_starts[0].0;

        // While V1 uploads, send V4 in the same room.
        app.on_files(vec![big("v4.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert!(starts(&commands(&mut receiver)).is_empty());

        // V1 completes -> p2 dispatches; V3 is waiting on p2, so V4 MUST NOT start yet!
        app.on_matrix(update(v1_id, 1, BigUploadState::Sent));
        let after_v1 = commands(&mut receiver);
        let p2_send = after_v1
            .iter()
            .find_map(|c| match c {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .expect("p2 must dispatch after V1");
        assert!(
            starts(&after_v1).is_empty(),
            "R3-3: V4 must not start while earlier V3 in the same scope waits on p2"
        );

        // p2 finishes -> V3 starts BEFORE V4!
        app.on_matrix(MatrixEvent::FilesSent(p2_send));
        let after_p2 = starts(&commands(&mut receiver));
        assert_eq!(after_p2.len(), 1);
        let v3_id = after_p2[0].0;
        assert_eq!(v3_id, 2, "R3-3: V3 (id=2) must start before V4 (id=3)");

        // V3 finishes -> now V4 starts!
        app.on_matrix(update(v3_id, 1, BigUploadState::Sent));
        let after_v3 = starts(&commands(&mut receiver));
        assert_eq!(after_v3.len(), 1);
        assert_eq!(after_v3[0].0, 3, "V4 (id=3) starts after V3 finishes");
    }

    /// What the worker is asked to note as waiting (a number and a name) and to forget
    /// again (a number), among `sent`.
    fn waiting_notes(sent: &[MatrixCmd]) -> Vec<(u64, Option<String>)> {
        sent.iter()
            .flat_map(|command| match command {
                MatrixCmd::BigUpload(BigUploadCmd::Waiting { files, .. }) => files
                    .iter()
                    .map(|file| (file.upload, Some(file.name.clone())))
                    .collect(),
                MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }) => {
                    uploads.iter().map(|upload| (*upload, None)).collect()
                }
                _ => Vec::new(),
            })
            .collect()
    }

    /// Uploads and files that wait their turn behind another upload are noted in the
    /// worker as under way, so that a page closed (or killed) before they go has them
    /// told at the next start, like an upload cut off; once they go on, or are taken
    /// off, or their room is gone, the note goes. The upload that starts is noted by the
    /// worker itself. One command for the files of a send: a paused tab's worker holds
    /// only a few. Before, only the upload that ran was noted: those waiting behind it
    /// were lost without a word.
    #[test]
    fn files_waiting_their_turn_are_noted_until_they_go_on() {
        let (mut app, mut receiver) = connected();
        let waiting = |name: &str| Some(name.to_owned());
        let worker_notes = |sent: &[MatrixCmd]| {
            sent.iter()
                .filter(|c| {
                    matches!(
                        c,
                        MatrixCmd::BigUpload(
                            BigUploadCmd::Waiting { .. } | BigUploadCmd::Forget { .. }
                        )
                    )
                })
                .count()
        };
        app.on_files(vec![big("v0.mp4")]);
        key(&mut app, KeyCode::Enter);
        assert!(waiting_notes(&commands(&mut receiver)).is_empty());
        app.on_files(vec![big("v1.mp4"), small("p2.png"), small("p2b.png")]);
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        assert_eq!(
            waiting_notes(&sent),
            [
                (WAITING_FILE + 1, waiting("p2.png")),
                (WAITING_FILE + 2, waiting("p2b.png")),
                (2, waiting("v1.mp4"))
            ]
        );
        assert_eq!(worker_notes(&sent), 2);
        app.on_files(vec![small("p3.png")]);
        key(&mut app, KeyCode::Enter);
        assert_eq!(
            waiting_notes(&commands(&mut receiver)),
            [(WAITING_FILE + 3, waiting("p3.png"))]
        );

        // Taken off: the queued upload, and a waiting file.
        let shown = |app: &App, waits: bool, id: u64| {
            app.messages()
                .iter()
                .position(|m| m.local.is_some_and(|l| l.waiting == waits && l.id == id))
                .expect("its stand-in")
        };
        app.timeline.selected = Some(shown(&app, false, 2));
        app.perform(Action::Delete);
        assert_eq!(waiting_notes(&commands(&mut receiver)), [(2, None)]);
        app.timeline.selected = Some(shown(&app, true, 3));
        app.perform(Action::Delete);
        assert_eq!(
            waiting_notes(&commands(&mut receiver)),
            [(WAITING_FILE + 3, None)]
        );

        // Gone on: p2 and p2b, once v0 (which they now wait behind) is in the send queue.
        // They stay noted until the send queue holds them too (before, they were
        // forgotten as they went to the worker, which may take a while to read them):
        // the worker is told which notes are theirs, and forgets each as its file gets
        // there. Nothing is left for the app to say once it answers (before, it said so
        // then, too late where the session had ended first).
        app.on_matrix(update(1, 1, BigUploadState::Sent));
        let sent = commands(&mut receiver);
        assert!(waiting_notes(&sent).is_empty());
        let sends = file_sends(&sent);
        assert_eq!(sends.len(), 1);
        let noted: Vec<&Vec<u64>> = sent
            .iter()
            .filter_map(|command| match command {
                MatrixCmd::SendFiles { noted, .. } => Some(noted),
                _ => None,
            })
            .collect();
        assert_eq!(noted, [&vec![WAITING_FILE + 1, WAITING_FILE + 2]]);
        app.on_matrix(MatrixEvent::FilesSent(sends[0]));
        let sent = commands(&mut receiver);
        assert!(waiting_notes(&sent).is_empty());
        assert_eq!(worker_notes(&sent), 0);

        // Their room gone: waiting files are forgotten with it.
        app.on_files(vec![big("v4.mp4")]);
        key(&mut app, KeyCode::Enter);
        app.on_files(vec![small("p5.png")]);
        key(&mut app, KeyCode::Enter);
        commands(&mut receiver);
        app.forget_big_uploads("!a");
        assert_eq!(
            waiting_notes(&commands(&mut receiver)),
            [(WAITING_FILE + 4, None)]
        );
    }

    /// Discriminates `R3-4`: while V0 is uploading, Send 2 queues `[V1 (Picked), p2 (in-memory)]`.
    /// Pressing `Del` on queued V1 must re-point p2 onto V0 (NO `SendFiles` emitted yet!) and
    /// dispatch p2 only once V0 finishes `Sent`.
    #[test]
    fn cancelling_queued_upload_repoints_deferred_followers_to_earlier_running_upload() {
        let (mut app, mut receiver) = connected();
        app.on_files(vec![big("v0.mp4")]);
        key(&mut app, KeyCode::Enter);
        let v0_id = starts(&commands(&mut receiver))[0].0;

        // Send 2: V1 (queued behind V0) + p2 (deferred after V1). Nothing is sent yet;
        // both are only noted as waiting, p2 as it is held back, then V1.
        app.on_files(vec![big("v1.mp4"), small("p2.png")]);
        key(&mut app, KeyCode::Enter);
        let sent = commands(&mut receiver);
        let said: Vec<String> = sent.iter().map(|command| format!("{command:?}")).collect();
        assert_eq!(
            said,
            ["BigUpload(Waiting(1 files))", "BigUpload(Waiting(1 files))"]
        );
        assert_eq!(
            waiting_notes(&sent),
            [
                (WAITING_FILE + 1, Some("p2.png".to_owned())),
                (2, Some("v1.mp4".to_owned()))
            ]
        );

        // Select V1's queued stand-in and press Del.
        let v1_row = app.rooms[0]
            .messages
            .iter()
            .position(|m| {
                m.local
                    == Some(crate::model::LocalUpload {
                        id: 2,
                        encrypting: false,
                        waiting: false,
                        reading: false,
                        unsure: false,
                    })
            })
            .expect("queued V1 stand-in must be visible");
        app.timeline.selected = Some(v1_row);
        app.perform(Action::Delete);

        // R3-4: p2 MUST NOT flush ahead of still-active V0! V1 is no longer noted.
        let cmds_after_del = commands(&mut receiver);
        assert_eq!(waiting_notes(&cmds_after_del), [(2, None)]);
        assert!(
            !cmds_after_del
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "R3-4: cancelling queued V1 must not dispatch p2 ahead of active V0"
        );
        assert!(
            waiting_stand_in(&app, 1).is_some(),
            "p2 must remain visible as waiting behind V0"
        );

        // Once V0 finishes Sent, p2 finally dispatches!
        app.on_matrix(update(v0_id, 1, BigUploadState::Sent));
        let cmds_after_v0 = commands(&mut receiver);
        assert!(
            cmds_after_v0
                .iter()
                .any(|c| matches!(c, MatrixCmd::SendFiles { .. })),
            "p2 must dispatch once earlier running V0 finishes"
        );
    }

    /// Discriminates `R3-9` (`attach.rs:347`): `attach_files` includes deferred in-memory
    /// upload bytes (`pending_browser_bytes()`) in the 32 MiB browser cap, refusing a new
    /// 18 MiB attachment while an 18 MiB deferred file is waiting behind a running big upload.
    #[test]
    fn browser_attach_files_counts_deferred_in_memory_bytes_against_pending_cap() {
        let (mut app, mut receiver) = connected();
        app.set_platform(crate::platform::Platform::Browser);

        // Send `[big1 (Picked), small1 (18 MiB in-memory)]` -> `small1` sits in deferred.
        let eighteen_mib: std::sync::Arc<[u8]> = vec![0x42u8; 18 * 1024 * 1024].into();
        app.on_files(vec![
            big("big1.mp4"),
            Picked::Read(Source::Bytes {
                name: "deferred18.bin".to_owned(),
                mime: String::new(),
                data: std::sync::Arc::clone(&eighteen_mib),
                video: None,
                small: None,
            }),
        ]);
        key(&mut app, KeyCode::Enter);
        let big1_id = starts(&commands(&mut receiver))[0].0;
        assert_eq!(app.pending_browser_bytes(), 18 * 1024 * 1024);

        // Composer has 0 pending bytes, yet attaching another 18 MiB exceeds 32 MiB because
        // `attach_files` accounts for `pending_browser_bytes()` (which includes deferred).
        app.on_files(vec![Picked::Read(Source::Bytes {
            name: "second18.bin".to_owned(),
            mime: String::new(),
            data: std::sync::Arc::clone(&eighteen_mib),
            video: None,
            small: None,
        })]);
        assert_eq!(
            app.pending_browser_bytes(),
            18 * 1024 * 1024,
            "second 18 MiB file must be refused while 18 MiB is deferred (18+18 > 32 MiB)"
        );
        assert!(
            toast(&app).contains("Too many files waiting in memory"),
            "expected memory-limit toast, got {:?}",
            toast(&app)
        );

        // Once big1 finishes and the deferred send settles, the 18 MiB file attaches cleanly.
        app.on_matrix(update(big1_id, 1, BigUploadState::Sent));
        let send_id = commands(&mut receiver)
            .iter()
            .find_map(|c| match c {
                MatrixCmd::SendFiles { send, .. } => Some(*send),
                _ => None,
            })
            .expect("deferred18 dispatched");
        app.on_matrix(MatrixEvent::FilesSent(send_id));
        assert_eq!(app.pending_browser_bytes(), 0);
        app.on_files(vec![Picked::Read(Source::Bytes {
            name: "second18.bin".to_owned(),
            mime: String::new(),
            data: eighteen_mib,
            video: None,
            small: None,
        })]);
        assert_eq!(app.pending_browser_bytes(), 18 * 1024 * 1024);
    }

    /// A later send's big upload in the same room waits behind an earlier send's deferred
    /// in-memory run until that deferred send settles (`FilesSent` or `FilesNotSent`),
    /// preserving message order across separate sends.
    #[test]
    fn later_send_picked_upload_waits_for_earlier_send_deferred_in_memory_run() {
        for settle_ok in [true, false] {
            let (mut app, mut receiver) = connected();
            // Send 1: V1 (spilled) + p2 (in-memory, deferred behind V1).
            app.on_files(vec![big("v1.mp4"), small("p2.png")]);
            key(&mut app, KeyCode::Enter);
            let first_starts = starts(&commands(&mut receiver));
            assert_eq!(first_starts.len(), 1);
            let v1_id = first_starts[0].0;

            // Send 2 while V1 uploads: V4 (spilled) must chain behind deferred p2.
            app.on_files(vec![big("v4.mp4")]);
            key(&mut app, KeyCode::Enter);
            assert!(starts(&commands(&mut receiver)).is_empty());

            // V1 finishes -> p2 dispatches as SendFiles, and V4 MUST NOT start yet.
            app.on_matrix(update(v1_id, 1, BigUploadState::Sent));
            let after_v1 = commands(&mut receiver);
            let p2_send = after_v1
                .iter()
                .find_map(|c| match c {
                    MatrixCmd::SendFiles { send, .. } => Some(*send),
                    _ => None,
                })
                .expect("deferred p2 must dispatch when V1 finishes");
            assert!(
                starts(&after_v1).is_empty(),
                "V4 must wait until deferred p2 settles before starting"
            );

            // Once p2 settles (either sent or failed), V4 starts.
            if settle_ok {
                app.on_matrix(MatrixEvent::FilesSent(p2_send));
            } else {
                app.on_matrix(MatrixEvent::FilesNotSent {
                    send: p2_send,
                    reason: "offline".to_owned(),
                });
            }
            let after_p2 = starts(&commands(&mut receiver));
            assert_eq!(after_p2.len(), 1, "V4 must start once deferred p2 settles");
            assert_eq!(after_p2[0].0, 2);
        }
    }

    /// Big uploads a closed or killed page cut off are told at the next start, by
    /// name, size and room, once the rooms are listed; and only once.
    #[test]
    fn uploads_a_closed_page_cut_off_are_told_at_the_next_start() {
        let (mut app, mut receiver) = connected();
        app.rooms.clear();
        let cut_off = |name: &str| Interrupted {
            room_id: "!film".to_owned(),
            name: name.to_owned(),
            size: 3 * 1024 * 1024 * 1024,
            waiting: false,
            maybe_sent: false,
        };
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut_off("holiday.mp4")],
            more: 0,
        });
        // No rooms yet: it waits for them, and the worker keeps them.
        assert_eq!(toast(&app), "");
        assert!(
            !commands(&mut receiver)
                .iter()
                .any(|command| matches!(command, MatrixCmd::BigUpload(_)))
        );
        let mut listed = crate::matrix::RoomSummary {
            encrypted: false,
            id: "!film".to_owned(),
            name: "Film night".to_owned(),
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
            call_participants: 0,
            lineage: Default::default(),
        };
        app.on_matrix(MatrixEvent::Rooms(vec![listed.clone()]));
        assert_eq!(
            toast(&app),
            format!(
                "An upload did not finish and was not sent: holiday.mp4 ({}) in Film night. \
                 Attach it again",
                human_size(3 * 1024 * 1024 * 1024)
            )
        );
        // Told: the worker keeps them no longer.
        let told: Vec<String> = commands(&mut receiver)
            .iter()
            .filter(|command| matches!(command, MatrixCmd::BigUpload(_)))
            .map(|command| format!("{command:?}"))
            .collect();
        assert_eq!(told, ["BigUpload(Told)"]);
        // Told once.
        app.toast = None;
        listed.unread = true;
        app.on_matrix(MatrixEvent::Rooms(vec![listed]));
        assert_eq!(toast(&app), "");

        // Several: how many, and the first.
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut_off("one.mp4"), cut_off("two.mp4")],
            more: 0,
        });
        assert!(
            toast(&app).starts_with("2 uploads did not finish and were not sent, one.mp4 ("),
            "{}",
            toast(&app)
        );

        // More than were noted: all of them are counted, the first named.
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut_off("one.mp4"), cut_off("two.mp4")],
            more: 5,
        });
        assert!(
            toast(&app).starts_with(
                "7 files were not sent (uploads cut off, or waiting their turn), one.mp4 ("
            ),
            "{}",
            toast(&app)
        );
        // Only counted, none named.
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: Vec::new(),
            more: 3,
        });
        assert_eq!(
            toast(&app),
            "3 files were not sent (uploads cut off, or waiting their turn). Attach them again"
        );
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: Vec::new(),
            more: 1,
        });
        assert_eq!(
            toast(&app),
            "A file was not sent (an upload cut off, or waiting its turn). Attach it again"
        );
    }

    /// On resume after a pause, what the app says of big uploads is said again in full:
    /// the worker may have dropped it (it holds only so many commands while paused).
    /// Uploads and files waiting are noted again, only what the app still has stays
    /// noted, and a cancel not answered yet is asked again. Before, a dropped note,
    /// forget or cancel was never made up: a file was lost without a word, or told as
    /// not sent although it was, and a cancelled upload went on.
    #[test]
    fn on_resume_the_big_uploads_are_told_again_in_full() {
        let (mut app, mut receiver) = connected();
        // A page without big uploads says nothing more on resume.
        app.resume_sync();
        let said: Vec<String> = commands(&mut receiver)
            .iter()
            .map(|command| format!("{command:?}"))
            .collect();
        assert_eq!(said, ["ResumeSync"]);

        // Three big films: the first runs (and is cancelled, the answer still to
        // come), the others wait.
        app.on_files(vec![big("one.mp4"), big("two.mp4"), big("three.mp4")]);
        key(&mut app, KeyCode::Enter);
        let _ = commands(&mut receiver);
        app.big_uploads.list[0].phase = Phase::Cancelling;
        app.resume_sync();
        let sent = commands(&mut receiver);
        let said: Vec<String> = sent.iter().map(|command| format!("{command:?}")).collect();
        assert_eq!(
            said,
            [
                "ResumeSync",
                "BigUpload(Waiting(2 files))",
                "BigUpload(Keep(3 files))",
                "BigUpload(Cancel(upload 1))"
            ]
        );
        assert_eq!(
            waiting_notes(&sent),
            [
                (2, Some("two.mp4".to_owned())),
                (3, Some("three.mp4".to_owned()))
            ]
        );
    }

    /// Once the uploads a page cut off are told of, every resume says so to the worker
    /// again, in case the word was dropped while it was paused: they are told once. Not
    /// before they are told of, and not after a logout. Before, a word dropped while the
    /// worker was paused was never said again, and the next start told them again.
    #[test]
    fn the_word_that_uploads_cut_off_were_told_of_is_said_again_on_resume() {
        let (mut app, mut receiver) = connected();
        let said = |receiver: &mut UnboundedReceiver<MatrixCmd>| -> Vec<String> {
            commands(receiver)
                .iter()
                .map(|command| format!("{command:?}"))
                .collect()
        };
        let cut = vec![Interrupted {
            room_id: "!a".to_owned(),
            name: "film.mp4".to_owned(),
            size: 5,
            waiting: false,
            maybe_sent: false,
        }];
        // No rooms to name yet: not told, and nothing to say on resume.
        let rooms = std::mem::take(&mut app.rooms);
        app.on_big_uploads_interrupted(cut.clone(), 0);
        app.resume_sync();
        assert_eq!(said(&mut receiver), ["ResumeSync"]);
        app.rooms = rooms;
        app.tell_interrupted_uploads();
        assert_eq!(said(&mut receiver), ["BigUpload(Told)"]);
        app.resume_sync();
        assert_eq!(said(&mut receiver), ["ResumeSync", "BigUpload(Told)"]);
        app.resume_sync();
        assert_eq!(said(&mut receiver), ["ResumeSync", "BigUpload(Told)"]);
        // A new start found more: not said until they are told of.
        let rooms = std::mem::take(&mut app.rooms);
        app.on_big_uploads_interrupted(cut, 0);
        app.resume_sync();
        assert_eq!(said(&mut receiver), ["ResumeSync"]);
        app.rooms = rooms;
        app.tell_interrupted_uploads();
        assert_eq!(said(&mut receiver), ["BigUpload(Told)"]);
        // A logout: what was told belongs to the session that ended.
        app.big_uploads.clear();
        app.resume_sync();
        assert_eq!(said(&mut receiver), ["ResumeSync"]);
    }

    /// Told at the next start: of one whose message was being handed to the send queue as the page
    /// closed, it is not said that it was not sent.
    #[test]
    fn a_big_file_that_may_have_been_sent_is_told_so_at_the_next_start() {
        let (mut app, mut receiver) = connected();
        // (Somebody writes: a window would take the next key.)
        type_text(&mut app, "hello");
        let cut = |name: &str, maybe_sent: bool| Interrupted {
            room_id: "!a".to_owned(),
            name: name.to_owned(),
            size: 5,
            waiting: false,
            maybe_sent,
        };
        let film = format!(
            "It is not known whether film.mp4 ({}) in Alpha was sent. Look before you attach it \
             again",
            human_size(5)
        );
        commands(&mut receiver);
        app.on_big_uploads_interrupted(vec![cut("film.mp4", true)], 0);
        assert_eq!(app.tell_later, [film.as_str()]);
        let told =
            |command: &MatrixCmd| matches!(command, MatrixCmd::BigUpload(BigUploadCmd::Told));
        assert!(commands(&mut receiver).iter().any(told));

        app.tell_later.clear();
        app.on_big_uploads_interrupted(vec![cut("film.mp4", true), cut("two.mp4", false)], 0);
        assert_eq!(app.tell_later, [film.as_str()]);
        assert!(
            toast(&app).starts_with("An upload did not finish and was not sent: two.mp4 ("),
            "{}",
            toast(&app)
        );
    }

    /// A file that was still waiting its turn when the page closed never started: it is
    /// told as a file not sent, not as an upload that did not finish; several as files,
    /// and a mix as both. Before, each was told as an upload cut off.
    #[test]
    fn a_file_that_waited_its_turn_is_told_as_not_sent() {
        let (mut app, _commands) = connected();
        let cut = |name: &str, waiting: bool| Interrupted {
            room_id: "!a".to_owned(),
            name: name.to_owned(),
            size: 5,
            waiting,
            maybe_sent: false,
        };
        app.on_big_uploads_interrupted(vec![cut("photo.png", true)], 0);
        assert_eq!(
            toast(&app),
            format!(
                "A file waiting to be sent was not sent: photo.png ({}) in Alpha. Attach it again",
                human_size(5)
            )
        );
        app.on_big_uploads_interrupted(vec![cut("one.png", true), cut("two.png", true)], 0);
        assert!(
            toast(&app).starts_with("2 files waiting to be sent were not sent, one.png ("),
            "{}",
            toast(&app)
        );
        app.on_big_uploads_interrupted(vec![cut("film.mp4", false), cut("two.png", true)], 0);
        assert!(
            toast(&app).starts_with(
                "2 files were not sent (uploads cut off, or waiting their turn), film.mp4 ("
            ),
            "{}",
            toast(&app)
        );
        app.on_big_uploads_interrupted(vec![cut("film.mp4", false)], 0);
        assert!(
            toast(&app).starts_with("An upload did not finish and was not sent: film.mp4 ("),
            "{}",
            toast(&app)
        );
    }
}
