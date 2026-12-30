//! Attaching files to a message: dropped or pasted paths, the `/upload` command with
//! Tab completion (in the browser: its file picker, and the files it hands over,
//! `App::on_files`), and the files waiting in the composer until Enter sends them.

pub(super) mod lost;

use std::collections::HashMap;

use super::{App, ComposeMode};
use crate::action::Pane;
use crate::clipboard::TempPicture;
use crate::format::Outgoing;
use crate::images::human_size;
use crate::input::{KeyCode, KeyModifiers};
use crate::matrix::MatrixCmd;
#[cfg(test)]
use crate::model::RoomKind;
use crate::model::{ItemRef, Message, OWN_NAME};
use crate::upload::{self, Chosen, Source};

/// Defensive ceiling on cumulative in-memory (`Source::Bytes`) attachments waiting in the
/// composer or handed to the worker across all rooms on the browser. Files spilled to
/// `Source::Picked` live in browser `File` handles outside wasm memory and do not count
/// against this cap.
pub(crate) const BROWSER_MAX_PENDING_BYTES: u64 = 32 * 1024 * 1024;

/// How many files the worker reads from this machine's disk at a time
/// (`user_fs::MAX_WORKER_USER_FS`, for memory and threads). Those of a further send wait, and are
/// noted: the next start tells of them if the app ends before they are read.
const SENDS_READ: usize = 4;
#[cfg(not(target_family = "wasm"))]
const _: () = assert!(SENDS_READ == crate::user_fs::MAX_WORKER_USER_FS);

/// How many sends with files on this machine's disk may be with the worker, read or waiting for
/// that: each reads one file at a time, and no more may stand in its line. One more is refused,
/// and stays in the composer.
const MAX_SENDS_OUT: usize = 16;
#[cfg(not(target_family = "wasm"))]
const _: () = assert!(MAX_SENDS_OUT == crate::user_fs::MAX_IN_LINE);
const TOO_MANY_SENDS: &str =
    "Too many files are waiting to be sent; your files and message are kept";
/// Del on a file that is being written into the send queue, which takes a moment. In the queue it is
/// a message on its way, and Del cancels it there. (A phone's two lines hold all of it.)
const TOO_LATE_TO_TAKE_OUT: &str = "This file is just being sent; cancel it again in a moment";

/// Where files wait: a room, or one thread of it (room id and what names the thread).
/// Like drafts, they belong to the conversation they were attached in.
pub type Scope = (String, Option<String>);

/// What a send handed to the worker, to give it back if none of it could be sent. Its
/// caption is kept with the drafts (`drafts::Hand::Files`).
struct Handed {
    scope: Scope,
    /// Without those that the user took out again.
    files: Vec<Option<Chosen>>,
    /// The first of `files` that the worker has not told of yet: those before it are in the
    /// send queue, or were refused and are back in the composer.
    from: usize,
    /// How many were refused, and why the first of them was.
    refused: Option<(usize, String)>,
}

/// Hand-written: which room and which files stay out of logs.
impl std::fmt::Debug for Handed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Handed({} files)", self.files.len())
    }
}

impl Handed {
    fn new(scope: Scope, files: Vec<Chosen>) -> Self {
        Self {
            scope,
            files: files.into_iter().map(Some).collect(),
            from: 0,
            refused: None,
        }
    }

    /// Those that the worker has not told of yet.
    fn on_their_way(&self) -> impl Iterator<Item = &Chosen> {
        self.files.iter().skip(self.from).flatten()
    }

    /// Whether one of those before `to`, which are in the send queue, is there without a word of
    /// the worker on it.
    fn went_untold(&self, to: usize) -> bool {
        let mut untold = self.files.iter().take(to).skip(self.from);
        untold.any(Option::is_some)
    }

    /// The worker reads files of it from the disk.
    fn reads_disk(&self) -> bool {
        on_disk(self.files.iter().flatten())
    }
}

/// Whether any of `files` is read from this machine's disk.
fn on_disk<'a>(files: impl IntoIterator<Item = &'a Chosen>) -> bool {
    files.into_iter().any(|file| file.path().is_some())
}

/// Files that came back into the composer by themselves, one of a send that goes on without
/// them, before the user has had a look at them ([`App::look_at_files_back`]).
struct FilesBack {
    scope: Scope,
    since: crate::time::Instant,
    files: Vec<Source>,
}

/// What loading the browser's page again now would lose ([`App::reload_loses`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReloadLoses {
    /// Files or a recording: waiting in a composer, being read or recorded, or on their way.
    pub files: bool,
    /// A recovery key that is shown, waits to be, or is being made.
    pub recovery_key: bool,
    /// A message handed to the worker and not answered yet.
    pub message: bool,
    /// A message begun to somebody there is no chat with yet, which is stored nowhere: the
    /// stopped page offers it ([`App::composer_text`]).
    pub begun_chat: bool,
    /// Such a message that waits for its account to log in again. It is offered to nobody.
    pub kept_chat: bool,
    /// A room archive being made.
    pub archive: bool,
    /// The text of a message being edited, which is stored nowhere either. The browser does
    /// not ask about it ([`Self::anything`]); a page that stopped names it.
    pub edit: bool,
}

impl ReloadLoses {
    /// Whether the browser asks before the page goes.
    pub fn anything(self) -> bool {
        let asked_about = Self {
            edit: false,
            ..self
        };
        asked_about != Self::default()
    }
}

#[derive(Default)]
pub struct AttachState {
    /// Files waiting to be sent.
    pub(super) pending: HashMap<Scope, Vec<Chosen>>,
    /// The draft put aside while an `/upload` command is typed.
    stash: HashMap<Scope, String>,
    /// The sends the worker has not answered yet, by their number. It reads the files
    /// only some time after it was handed them, so no picture of ours goes while one
    /// is out; and each answer finds its own files, whichever comes first.
    handed: HashMap<u64, Handed>,
    /// Files that have just come back into the open conversation's composer.
    back: Option<FilesBack>,
    /// Sends numbered so far; kept by `clear`, so that an answer from before a logout is
    /// never taken for that of new files (their caption is held under the number too).
    sends: u64,
    /// The largest file the server accepts, once it has said so.
    pub limit: Option<u64>,
    /// The last draw had no room to show the waiting files.
    pub hidden: bool,
    /// Pictures pasted from the clipboard: files of ours, each removed (by being
    /// dropped) once no chip and no send needs it any more.
    pub(super) pasted: Vec<TempPicture>,
    /// Voice messages recorded here: files of ours with their length and waveform,
    /// kept and removed exactly as the pasted pictures are.
    pub(super) voices: Vec<super::voice::VoiceNote>,
    /// The clipboard is being read for this conversation; the number tells the answer
    /// from that of a reading given up before.
    pub(super) reading: Option<(u64, Scope)>,
    /// Readings asked for so far; kept by `clear`, so that an answer from before a
    /// logout is never taken for that of a new reading.
    pub(super) readings: u64,
    /// Picked, pasted, or dropped files the shell is currently reading.
    pub(super) reading_files: usize,
    /// When a reload of the browser's page was last held up because of the files that wait
    /// ([`App::files_hold_reload`]).
    reload_asked: Option<crate::time::Instant>,
    /// The user chose to load the page again anyway: the files that wait hold it no longer.
    /// Cleared when another one comes.
    leaving_anyway: bool,
    /// How often everything was forgotten (`clear`): files chosen before a logout go
    /// nowhere after it.
    pub(super) session: u64,
    /// A reading for the run loop to start.
    pub(super) paste_request: Option<crate::clipboard::Request>,
    /// Videos attached here that are being looked at or converted, one for each chip
    /// (`app::transcode`); dropped (and so stopped) when their chip goes.
    pub(super) conversions: Vec<super::transcode::Conversion>,
    /// Looks at videos for the run loop to start.
    pub(super) transcode_starts: Vec<crate::transcode::Request>,
    /// Videos converted here: files of ours, kept and removed as the pasted pictures are.
    pub(super) converted: Vec<super::transcode::Kept>,
    /// Conversions numbered so far; kept by `clear`, as `readings` is.
    pub(super) conversion_ids: u64,
    /// What the last look for ffmpeg found, for the doctor; kept by `clear`.
    pub(super) video_found: Option<crate::transcode::Found>,
}

/// Hand-written: rooms, file paths and drafts stay out of logs; counts say enough.
impl std::fmt::Debug for AttachState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttachState")
            .field(
                "pending",
                &self.pending.values().map(Vec::len).sum::<usize>(),
            )
            .field("stash", &self.stash.len())
            .field("handed", &self.handed)
            .field("back", &self.back.as_ref().map(|back| back.files.len()))
            .field("sends", &self.sends)
            .field("limit", &self.limit)
            .field("hidden", &self.hidden)
            .field("pasted", &self.pasted.len())
            .field("voices", &self.voices.len())
            .field(
                "reading",
                &self.reading.as_ref().map(|(reading, _)| reading),
            )
            .field("readings", &self.readings)
            .field("reading_files", &self.reading_files)
            .field("reload_asked", &self.reload_asked.is_some())
            .field("leaving_anyway", &self.leaving_anyway)
            .field("paste_request", &self.paste_request.is_some())
            .field("conversions", &self.conversions)
            .field("transcode_starts", &self.transcode_starts.len())
            .field("converted", &self.converted.len())
            .field("conversion_ids", &self.conversion_ids)
            .field("video_found", &self.video_found)
            .finish()
    }
}

impl AttachState {
    /// The number of the send handed to the worker last.
    #[cfg(test)]
    pub(super) fn last_send(&self) -> u64 {
        self.sends
    }

    /// For the tests: since when the files that came back by themselves are there.
    #[cfg(test)]
    pub(super) fn back_since(&mut self) -> Option<&mut crate::time::Instant> {
        self.back.as_mut().map(|back| &mut back.since)
    }

    /// Whether files wait to be sent in a conversation of room `room_id` (a voice
    /// message, a picture, any file), or a send from one is out (handed to the worker,
    /// not answered: if it fails, its files come back there).
    pub(super) fn outgoing_in(&self, room_id: &str) -> bool {
        self.pending
            .iter()
            .any(|(scope, files)| scope.0 == room_id && !files.is_empty())
            || self.handed.values().any(|handed| handed.scope.0 == room_id)
    }

    /// The files that are with the worker, each with its conversation, until it says of one that it
    /// is in the send queue, or not sent, or out.
    pub(super) fn on_their_way(&self) -> impl Iterator<Item = (&Scope, &Chosen)> {
        let all = self.handed.values();
        all.flat_map(|handed| handed.on_their_way().map(|file| (&handed.scope, file)))
    }

    /// Whether files of `send` are among them.
    pub(super) fn has_on_their_way(&self, send: u64) -> bool {
        let handed = self.handed.get(&send);
        handed.is_some_and(|handed| handed.on_their_way().next().is_some())
    }

    /// Whether the files of `send` are with the worker, which has not said yet what became of them.
    pub(super) fn is_out(&self, send: u64) -> bool {
        self.handed.contains_key(&send)
    }

    /// The files waiting in `scope`.
    pub fn files(&self, scope: Option<&Scope>) -> &[Chosen] {
        scope
            .and_then(|scope| self.pending.get(scope))
            .map_or(&[], Vec::as_slice)
    }

    /// The draft put aside in `scope` for an `/upload` command; empty if none was.
    pub fn stashed(&self, scope: &Scope) -> &str {
        self.stash.get(scope).map_or("", String::as_str)
    }

    /// The conversations where one was.
    pub fn stashes(&self) -> impl Iterator<Item = &Scope> {
        self.stash.keys()
    }

    /// Takes the draft that waits in `scope` for an `/upload` command.
    pub fn take_stashed(&mut self, scope: &Scope) -> String {
        self.stash.remove(scope).unwrap_or_default()
    }

    /// Prepends `draft` above any draft already stashed for `/upload` in `scope` (or
    /// stashes `draft` alone if the slot is empty), without duplicating identical text.
    pub fn merge_stashed_draft(&mut self, scope: Scope, draft: String) {
        if draft.is_empty() {
            return;
        }
        match self.stash.get_mut(&scope) {
            Some(existing) if !existing.trim().is_empty() => {
                if existing.trim() != draft.trim() {
                    *existing = format!("{draft}\n\n{existing}");
                }
            }
            _ => {
                self.stash.insert(scope, draft);
            }
        }
    }

    /// Drops what waits in a room and its threads: the room is gone.
    #[cfg(test)]
    pub fn forget_room(&mut self, room_id: &str) {
        self.pending.retain(|(room, _), _| room != room_id);
        self.stash.retain(|(room, _), _| room != room_id);
        self.sweep_with(None);
    }

    /// Like [`Self::forget_room`], preserving temporary files/voice notes still waiting in
    /// other rooms' deferred sends (`uploads N3`).
    pub(super) fn forget_room_with(
        &mut self,
        room_id: &str,
        big_uploads: &super::big_upload::BigUploads,
    ) {
        self.pending.retain(|(room, _), _| room != room_id);
        self.stash.retain(|(room, _), _| room != room_id);
        self.sweep_with(Some(big_uploads));
    }

    /// Forgets everything (a logout), which stops the conversions going on; the count of
    /// sends goes on.
    pub fn clear(&mut self) {
        let readings = self.readings;
        let conversion_ids = self.conversion_ids;
        let video_found = self.video_found;
        let sends = self.sends;
        let session = self.session + 1;
        *self = Self::default();
        self.readings = readings;
        self.conversion_ids = conversion_ids;
        self.video_found = video_found;
        self.sends = sends;
        self.session = session;
    }

    /// Stops the conversions whose chip is gone, and removes the files of ours (pasted
    /// pictures, voice messages, converted videos) that nothing needs any more: no chip
    /// shows them, no deferred send holds them, and the worker has answered every send
    /// (it may still be about to read one that went). Called wherever a chip goes or a
    /// send is answered.
    pub(super) fn sweep_with(&mut self, big_uploads: Option<&super::big_upload::BigUploads>) {
        let pending = &self.pending;
        self.conversions
            .retain(|conversion| conversion.waits_in(pending));
        let conversions = &self.conversions;
        self.transcode_starts.retain(|start| {
            conversions
                .iter()
                .any(|conversion| conversion.id() == start.id)
        });
        if !self.handed.is_empty() {
            return;
        }
        let pending = &self.pending;
        let waits_path = |path: &std::path::Path| {
            pending
                .values()
                .flatten()
                .any(|file| file.path() == Some(path))
                || big_uploads.is_some_and(|uploads| uploads.holds_deferred_path(path))
        };
        let waits_voice = |voice: &super::voice::VoiceNote| {
            pending
                .values()
                .flatten()
                .any(|file| voice.matches_source(&file.source))
                || big_uploads.is_some_and(|uploads| uploads.holds_deferred_voice(voice))
        };
        self.pasted.retain(|picture| waits_path(picture.path()));
        self.voices.retain(waits_voice);
        self.converted.retain(|video| waits_path(video.path()));
    }

    /// Cumulative bytes of `Source::Bytes` attachments currently held in memory across
    /// every room's composer and in-flight worker sends (`Source::Picked` files stay
    /// outside wasm memory and count as 0).
    pub(crate) fn in_memory_bytes(&self) -> u64 {
        let handed = self.handed.values().flat_map(|handed| &handed.files);
        self.pending
            .values()
            .flatten()
            .chain(handed.flatten())
            .filter_map(|file| match &file.source {
                Source::Bytes { data, .. } => Some(data.len() as u64),
                Source::Path(_) | Source::Picked(_) => None,
            })
            .fold(0u64, u64::saturating_add)
    }

    /// How many files wait in the composers or are being read for them, without the voice
    /// messages recorded here (`App::voice_at_stake` asks for those).
    fn waiting(&self) -> usize {
        let waiting = self.pending.values().flatten();
        waiting.filter(|file| self.voice(file).is_none()).count() + self.reading_files
    }

    /// How many sends with files on the disk the worker was handed and has not answered.
    fn read_from_disk(&self) -> usize {
        let handed = self.handed.values();
        handed.filter(|send| send.reads_disk()).count()
    }

    /// A send was handed to the worker and not answered yet.
    pub(crate) fn sends_out(&self) -> bool {
        !self.handed.is_empty()
    }

    /// The voice message recorded here that waits as `file`, if it is one.
    pub fn voice(&self, file: &Chosen) -> Option<&super::voice::VoiceNote> {
        self.voices
            .iter()
            .find(|voice| voice.matches_source(&file.source))
    }

    /// A recording joins the files waiting in `scope`.
    pub(super) fn add_voice(&mut self, scope: Scope, voice: super::voice::VoiceNote, size: u64) {
        self.pending.entry(scope).or_default().push(Chosen {
            source: voice.to_source(),
            name: super::voice::VOICE_NAME.to_owned(),
            size,
        });
        self.voices.push(voice);
    }
}

impl App {
    /// Sweeps temporary attachment state while preserving any voice notes or temporary
    /// files held inside deferred in-memory sends (`uploads N3`).
    pub(super) fn sweep_attachments(&mut self) {
        self.attach.sweep_with(Some(&self.big_uploads));
    }

    /// Cumulative bytes of in-memory (`Source::Bytes`) attachments currently waiting in
    /// the composer or in-flight to the worker across all rooms. Used by the browser
    /// shell to spill additional picked files to `Source::Picked` before reading them
    /// whole into wasm linear memory.
    pub fn pending_browser_bytes(&self) -> u64 {
        self.attach
            .in_memory_bytes()
            .saturating_add(self.big_uploads.deferred_in_memory_bytes())
    }

    /// Updates how many picked, pasted, or dropped files the shell is currently reading.
    pub fn set_reading_files(&mut self, count: usize) {
        if self.attach.reading_files != count {
            if count > self.attach.reading_files {
                self.attach.leaving_anyway = false;
            }
            self.attach.reading_files = count;
            self.dirty = true;
        }
    }

    /// How many picked, pasted, or dropped files the shell is currently reading.
    pub(crate) fn reading_files(&self) -> usize {
        self.attach.reading_files
    }

    /// A send was handed to the worker and not answered yet: at the end, the shell
    /// gives the worker longer to finish.
    pub fn sends_out(&self) -> bool {
        self.attach.sends_out()
            || self.big_uploads.running()
            || self.drafts.texts_out()
            || self.edits.any_out()
    }

    /// What loading the browser's page again now would lose: files that wait to be sent or
    /// are on their way, a voice message recorded here, a message on its way, one begun to
    /// somebody there is no chat with yet, a recovery key, or a room archive being made. The
    /// one place that knows: the browser asks before the page goes (`beforeunload`), an update
    /// that would load it again waits (`service_worker::sending`), also one that another tab
    /// started, and a page that was refused a write while it was frozen does not load again by
    /// itself but says what is to be done again (`page::reload_to_continue`).
    pub fn reload_loses(&self) -> ReloadLoses {
        let begun_chat = self.message_at_stake();
        ReloadLoses {
            files: self.attach.sends_out()
                || self.big_uploads.running()
                || self.voice_at_stake()
                || self.files_at_stake(),
            recovery_key: self.recovery_at_stake(),
            message: self.drafts.texts_out() || self.edits.any(),
            begun_chat: begun_chat && self.message_written(),
            kept_chat: begun_chat && !self.message_written(),
            archive: self.archive_runs(),
            edit: matches!(self.compose_mode, ComposeMode::Edit(_))
                && !self.composer.text().trim().is_empty(),
        }
    }

    /// Whether that is anything at all.
    pub fn reload_held(&self) -> bool {
        self.reload_loses().anything()
    }

    /// Whether files wait that only the user can give the browser's page again.
    fn files_at_stake(&self) -> bool {
        self.attach.waiting() > 0 && !self.attach.leaving_anyway
    }

    /// Whether loading the browser's page again waits, and why, in a toast: files that wait
    /// to be sent would be lost. It holds once: a second try within
    /// [`crate::recovery::LEAVE_AGAIN`] goes ahead, as with a voice message
    /// ([`Self::voice_holds_leaving`]).
    pub(super) fn files_hold_reload(&mut self) -> bool {
        let asked = self.attach.reload_asked.take();
        if !self.files_at_stake() {
            return false;
        }
        let now = crate::time::Instant::now();
        if asked.is_some_and(|at| now.saturating_duration_since(at) < crate::recovery::LEAVE_AGAIN)
        {
            self.attach.leaving_anyway = true;
            return false;
        }
        self.attach.reload_asked = Some(now);
        self.show_toast(match self.attach.waiting() {
            1 => "A file is not sent yet. Reload again to leave anyway: you would have to add \
                  it again."
                .to_owned(),
            n => format!(
                "{n} files are not sent yet. Reload again to leave anyway: you would have to \
                 add them again."
            ),
        });
        true
    }

    /// A message was handed to the worker and not answered yet: its draft is cleared
    /// only once the answer says the send queue holds it, so the shell waits a moment
    /// for that answer before it stops the worker.
    pub fn texts_out(&self) -> bool {
        self.drafts.texts_out()
    }

    /// The files waiting to be sent to the open room.
    pub(crate) fn attachments(&self) -> &[Chosen] {
        self.attach.files(self.attach_scope().as_ref())
    }

    /// The conversation files are attached to right now: the open thread, else the room.
    pub(crate) fn attach_scope(&self) -> Option<Scope> {
        let room = self.room()?;
        Some((room.id.clone(), self.thread_key().map(str::to_owned)))
    }

    /// Whether files can be attached here; says why not.
    pub(super) fn can_attach(&mut self) -> bool {
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            self.show_toast("Finish editing before attaching a file");
            false
        } else if let Some(hint) = self
            .room()
            .filter(|room| room.is_pending())
            .map(|room| room.kind.pending_hint())
        {
            self.show_toast(hint);
            false
        } else {
            self.room().is_some()
        }
    }

    /// Adds files to the open room's waiting ones and returns how many were taken.
    /// A refusal is explained.
    pub(super) fn attach_files(&mut self, files: Vec<Chosen>) -> usize {
        let Some(scope) = self.attach_scope() else {
            return 0;
        };
        let taken = self.attach_files_to(&scope, files);
        if taken > 0 {
            self.fs_queries.pending_send = None;
            self.set_focus(Pane::Composer);
        }
        taken
    }

    /// [`Self::attach_files`] for any conversation, open or not; what is on screen stays.
    pub(super) fn attach_files_to(&mut self, scope: &Scope, files: Vec<Chosen>) -> usize {
        let mut taken = 0;
        let mut refusal = None;
        let mut videos = Vec::new();
        let mut in_memory = if self.platform.is_browser() {
            self.pending_browser_bytes()
        } else {
            0
        };
        for file in files {
            let too_large = self.size_refusal(&file.name, file.size);
            let bytes_len = match &file.source {
                Source::Bytes { data, .. } => Some(data.len() as u64),
                Source::Path(_) | Source::Picked(_) => None,
            };
            let waiting = self.attach.pending.entry(scope.clone()).or_default();
            // The same file (including when the second pick spilled past the in-memory
            // batch budget to `Source::Picked`), or a video converted from it.
            let converted = &self.attach.converted;
            let same = |other: &Chosen| {
                other.source == file.source
                    || same_picked_attachment(other, &file)
                    || converted.iter().any(|kept| kept.made_of(other, &file))
            };
            if waiting.iter().any(same) {
                refusal = Some(format!("{} is already attached", file.name));
            } else if let Some(reason) = too_large {
                refusal = Some(reason);
            } else if self.platform.is_browser()
                && let Some(len) = bytes_len
                && in_memory.saturating_add(len) > BROWSER_MAX_PENDING_BYTES
            {
                refusal =
                    Some("Too many files waiting in memory — send or remove some first".to_owned());
            } else {
                if let Some(len) = bytes_len {
                    in_memory = in_memory.saturating_add(len);
                }
                if let Some(path) = file.path() {
                    videos.push((path.to_owned(), file.name.clone()));
                }
                waiting.push(file);
                taken += 1;
            }
        }
        if taken > 0 {
            self.attach.leaving_anyway = false;
        }
        for (path, name) in videos {
            self.look_at_video(scope, path, name);
        }
        if let Some(reason) = refusal {
            self.show_toast(reason);
        }
        taken
    }

    /// A paste that is nothing but the paths of existing files (what a terminal types
    /// when files are dropped on it) attaches them. False: it is plain text (or handled
    /// synchronously without touching the filesystem).
    ///
    /// Path-like pastes are inserted into the active input immediately so
    /// typing right after a non-existent path, pasting two paths quickly, or hitting a
    /// hung/busy disk check never drops the user's pasted text. If the async check finds
    /// local files and the pasted text is still intact, it swaps the text for attachments.
    pub(super) fn attach_pasted(&mut self, text: &str, first_line: &str) -> bool {
        // In the browser no pasted text names a file: files come through `on_files`.
        if self.platform.is_browser() {
            return false;
        }
        // Where no file can be attached (an edit, an invitation or pending knock), a path is text.
        let pending = self.room().is_none_or(|room| room.is_pending());
        if pending || matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return false;
        }
        // Fast syntactic check (zero filesystem I/O): ordinary prose/URLs paste immediately.
        if !upload::looks_like_dropped_paths(text) {
            return false;
        }
        let original_focus = self.focus;
        let pre_paste_sidebar_cursor = self.sidebar.cursor;
        let (pre_paste_text, expected_after_paste, inserted_text) = match original_focus {
            Pane::Sidebar => {
                let before = self.sidebar.filter.as_str().to_owned();
                // (Not by `edit_line`: if these are files the text goes out again, and whether
                // the filter was opened to type into must be as before.)
                if self.sidebar.filter.paste(first_line).changed() {
                    self.sidebar.cursor = 0;
                    self.sidebar.reveal_cursor = true;
                }
                let after = self.sidebar.filter.as_str().to_owned();
                let inserted = after
                    .strip_prefix(&before)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| first_line.to_owned());
                (before, after, inserted)
            }
            Pane::Timeline | Pane::Composer => {
                let before = self.composer.text().to_owned();
                self.set_focus(Pane::Composer);
                self.insert_composer_text(text);
                self.allow_text_edit_reopen_completion();
                let after = self.composer.text().to_owned();
                let inserted = after
                    .strip_prefix(&before)
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| text.to_owned());
                (before, after, inserted)
            }
        };
        let id = self.fs_queries.alloc_id();
        self.fs_queries.paste_paths = Some(super::fs_query::PendingPastePaths {
            id,
            started_at: crate::time::Instant::now(),
            focus: original_focus,
            scope: self.attach_scope(),
            pre_paste_text,
            expected_after_paste,
            inserted_text,
            pre_paste_sidebar_cursor,
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::PastePaths {
                text: text.to_owned(),
                first_line: first_line.to_owned(),
            },
        });
        true
    }

    pub(super) fn finish_paste_paths(
        &mut self,
        id: u64,
        _text: &str,
        _first_line: &str,
        dropped: Option<Vec<Result<Chosen, String>>>,
    ) {
        if self
            .fs_queries
            .paste_paths
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.paste_paths.take() else {
            return;
        };
        let Some(results) = dropped else {
            // Not existing local files: the pasted text is already in the input.
            self.dirty = true;
            return;
        };
        let room_pending = self.room().is_none_or(|room| room.is_pending());
        if room_pending
            || matches!(self.compose_mode, ComposeMode::Edit(_))
            || self.attach_scope() != pending.scope
        {
            self.dirty = true;
            return;
        }
        // Only swap the pasted text for attachments if the text is still untouched at the
        // tail (or matches the exact post-paste snapshot). If the user typed after it, keep
        // their text untouched.
        let swapped = match pending.focus {
            Pane::Sidebar => {
                if self.sidebar.filter.as_str() == pending.expected_after_paste {
                    self.sidebar.filter.set(&pending.pre_paste_text);
                    self.sidebar.cursor = pending.pre_paste_sidebar_cursor;
                    true
                } else if !pending.inserted_text.is_empty()
                    && let Some(prefix) = self
                        .sidebar
                        .filter
                        .as_str()
                        .strip_suffix(&pending.inserted_text)
                {
                    let kept = prefix.to_owned();
                    self.sidebar.filter.set(&kept);
                    true
                } else {
                    false
                }
            }
            Pane::Timeline | Pane::Composer => {
                if self.composer.text() == pending.expected_after_paste {
                    self.composer.set_text(&pending.pre_paste_text);
                    true
                } else if !pending.inserted_text.is_empty()
                    && let Some(prefix) = self.composer.text().strip_suffix(&pending.inserted_text)
                {
                    let kept = prefix.to_owned();
                    self.composer.set_text(&kept);
                    true
                } else {
                    false
                }
            }
        };
        if !swapped {
            self.dirty = true;
            return;
        }
        let mut files = Vec::new();
        for result in results {
            match result {
                Ok(file) => files.push(file),
                // It is a file, so it is not typed out as text either.
                Err(reason) => self.show_toast(reason),
            }
        }
        // A drop answers an `/upload` command that was being typed.
        if self.attach_files(files) > 0 && upload::command_argument(self.composer.text()).is_some()
        {
            self.restore_draft();
        }
        self.dirty = true;
    }

    pub(super) fn remove_attachment(&mut self, index: usize) {
        if let Some(scope) = self.attach_scope()
            && let Some(waiting) = self.attach.pending.get_mut(&scope)
            && index < waiting.len()
        {
            let removed = waiting.remove(index);
            self.fs_queries.pending_send = None;
            self.stop_draft_audio_for(&super::voice::DraftKey::from_source(&removed.source));
            self.sweep_attachments();
        }
    }

    /// Forgets the waiting files of the open conversation, and a draft put aside for
    /// an `/upload` command there. False if there was neither. Files that came back in this
    /// very moment were not meant, and stay.
    pub(super) fn clear_attachments(&mut self) -> bool {
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let had_draft = self.attach.stash.remove(&scope).is_some();
        let mut waiting = self.attach.pending.remove(&scope).unwrap_or_default();
        let had = waiting.len();
        let back = self.files_back_unseen().unwrap_or_default();
        waiting.retain(|file| back.contains(&file.source));
        let removed = waiting.len() < had;
        if !waiting.is_empty() {
            self.attach.pending.insert(scope, waiting);
        }
        if removed {
            self.fs_queries.pending_send = None;
            self.stop_draft_audio();
        }
        self.sweep_attachments();
        had_draft || had > 0
    }

    /// Alt-A and the paperclip: starts an `/upload` command. A draft that is being
    /// written comes back when the file is chosen, as its caption. In the browser: its
    /// file picker, and the draft stays where it is.
    pub(super) fn begin_attach(&mut self) {
        if !self.can_attach() {
            return;
        }
        let Some(scope) = self.attach_scope() else {
            return;
        };
        self.set_focus(Pane::Composer);
        if self.platform.is_browser() {
            self.pick_files(false, true);
            return;
        }
        if upload::command_argument(self.composer.text()).is_some() {
            return;
        }
        // (Below what waits there already, if anything does.)
        let waits = self.attach.take_stashed(&scope);
        let draft = super::drafts::above(&waits, &self.composer.take());
        if !draft.trim().is_empty() {
            self.attach.stash.insert(scope, draft);
        }
        self.composer.set_text("/upload ");
        // Suggestions for what was put aside are not for this.
        self.complete.close_popup();
    }

    /// The draft that was put aside for an `/upload` command comes back.
    pub(super) fn restore_draft(&mut self) {
        let draft = self
            .attach_scope()
            .and_then(|scope| self.attach.stash.remove(&scope))
            .unwrap_or_default();
        self.composer.set_text(&draft);
        // Put back, not typed: no typing notice for it.
        self.typing_from = None;
        // As after any other command: a draft may be aside for it too. (Not where it was
        // put aside for the command that is back in the composer.)
        if !super::drafts::starts_with_slash(&draft) {
            self.restore_aside_draft();
        }
    }

    /// Puts back the draft that `/upload` set aside for `scope` (or clears `/upload `),
    /// whether that conversation is still open or waiting in the background.
    pub(super) fn restore_draft_for(&mut self, scope: &Scope) {
        if self.attach_scope().as_ref() == Some(scope) {
            if upload::command_argument(self.composer.text()).is_some() {
                self.restore_draft();
            }
            return;
        }
        match &scope.1 {
            None => {
                let Some(index) = self.rooms.iter().position(|room| room.id == scope.0) else {
                    return;
                };
                let open = self.open_index();
                let is_upload =
                    upload::command_argument(self.room_draft_mut(index, open)).is_some();
                if is_upload {
                    let restored = self.attach.stash.remove(scope).unwrap_or_default();
                    *self.room_draft_mut(index, open) = restored;
                }
            }
            Some(key) => {
                let stash = &mut self.attach.stash;
                self.threads.replace_draft_if_upload(&scope.0, key, || {
                    stash.remove(scope).unwrap_or_default()
                });
            }
        }
    }

    /// Enter on an `/upload` command: the file joins the waiting ones (nothing is sent
    /// yet) and the draft comes back. False if the composer holds no such command.
    pub(super) fn upload_command(&mut self) -> bool {
        let text = self.composer.text().to_owned();
        if upload::is_command_with_text_below(&text) {
            self.show_toast("Take the command or the text below it out first");
            return true;
        }
        let Some(argument) = upload::command_argument(&text) else {
            return false;
        };
        if !self.can_attach() {
            return true;
        }
        // No path names a file in the browser: the command asks for its picker.
        if self.platform.is_browser() {
            self.restore_draft();
            self.pick_files(false, true);
            return true;
        }
        let Some(scope) = self.attach_scope() else {
            return true;
        };
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_some_and(|pending| pending.composer_snapshot == text && pending.scope == scope)
        {
            return true;
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.upload_command = Some(super::fs_query::PendingUploadCommand {
            id,
            started_at: crate::time::Instant::now(),
            composer_snapshot: text.clone(),
            scope: scope.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::UploadCommand {
                argument: argument.to_owned(),
                composer_snapshot: text,
                scope,
            },
        });
        true
    }

    pub(super) fn finish_upload_command(
        &mut self,
        id: u64,
        composer_snapshot: &str,
        scope: &Scope,
        result: Result<Vec<Chosen>, String>,
    ) {
        if self
            .fs_queries
            .upload_command
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        self.fs_queries.upload_command = None;
        if self.composer.text() != composer_snapshot
            || self.attach_scope().as_ref() != Some(scope)
            || !self.can_attach()
        {
            return;
        }
        match result {
            Ok(files) => {
                let wanted = files.len();
                // The command stays for fixing if not all of it could be attached.
                if self.attach_files(files) == wanted {
                    self.restore_draft();
                    // The Enter that ran the command does not send the file, too.
                    self.enter_may_be_down();
                }
            }
            Err(reason) => self.show_toast(reason),
        }
        self.dirty = true;
    }

    /// Keys that mean something else while files are being attached. True if used.
    pub(super) fn attach_key(&mut self, code: KeyCode, mods: KeyModifiers) -> bool {
        // The text of a message being edited is never a command.
        if matches!(self.compose_mode, ComposeMode::Edit(_)) {
            return false;
        }
        match (code, mods) {
            (KeyCode::Tab, KeyModifiers::NONE) => self.complete_upload_path(),
            // Backspace in an empty message takes the last file off again, of those that the
            // user can have seen.
            (KeyCode::Backspace, _) if self.composer.is_empty() => {
                let back = self.files_back_unseen().unwrap_or_default();
                let last = self
                    .attachments()
                    .iter()
                    .rposition(|file| !back.contains(&file.source));
                let any = !self.attachments().is_empty();
                if let Some(last) = last {
                    self.remove_attachment(last);
                }
                any
            }
            // Esc gives up an `/upload` command and brings the draft back.
            (KeyCode::Esc, KeyModifiers::NONE)
                if upload::command_argument(self.composer.text()).is_some() =>
            {
                self.restore_draft();
                true
            }
            _ => false,
        }
    }

    /// Tab in an `/upload` command completes the path. False anywhere else, and in the
    /// browser, where no path names a file (the command opens its file picker).
    fn complete_upload_path(&mut self) -> bool {
        if self.platform.is_browser() {
            return false;
        }
        let text = self.composer.text().to_owned();
        let Some(argument) = upload::command_argument(&text) else {
            return false;
        };
        let command = text[..text.len() - argument.len()].to_owned();
        if !command.ends_with(char::is_whitespace) {
            // Only the command's name so far.
            self.composer.set_text(&format!("{command} "));
            return true;
        }
        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_some_and(|pending| pending.snapshot == text)
        {
            // Keep the existing in-flight query and its 2 s timeout deadline.
            return true;
        }
        let id = self.fs_queries.alloc_id();
        self.fs_queries.upload_complete = Some(super::fs_query::PendingUploadComplete {
            id,
            started_at: crate::time::Instant::now(),
            snapshot: text.clone(),
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::UploadComplete {
                command,
                argument: argument.to_owned(),
                composer_snapshot: text,
            },
        });
        true
    }

    pub(super) fn finish_upload_complete(
        &mut self,
        id: u64,
        command: &str,
        composer_snapshot: &str,
        completion: Option<upload::Completion>,
    ) {
        if self
            .fs_queries
            .upload_complete
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        self.fs_queries.upload_complete = None;
        if self.composer.text() != composer_snapshot {
            return;
        }
        match completion {
            Some(completion) => {
                if let Some(choices) = super::format_completion_options(&completion.options) {
                    self.show_toast(choices);
                }
                self.composer
                    .set_text(&format!("{command}{}", completion.text));
            }
            None => self.show_toast("No file or folder matches"),
        }
        self.dirty = true;
    }

    /// Enter with files waiting: sends them, the text as the caption of the first.
    /// False if no files are waiting.
    pub(super) fn send_attachments(&mut self) -> bool {
        let files = self.attachments().to_vec();
        let Some(room) = self.room() else {
            return false;
        };
        if files.is_empty() {
            return false;
        }
        if room.is_pending() {
            let hint = room.kind.pending_hint();
            self.show_toast(hint);
            return true;
        }
        // A video being converted goes neither as it is nor without the others.
        if self.conversion_refuses_send() {
            return true;
        }
        // Nor files that came back in this very moment, with what was being written: that
        // goes alone.
        if let Some(back) = self.files_back_unseen() {
            let written = !self.composer.text().trim().is_empty();
            if written && files.iter().all(|file| back.contains(&file.source)) {
                return false;
            }
            self.ask_to_send_again("the files");
            return true;
        }
        // Never send what is not on the screen.
        if self.attach.hidden {
            self.show_toast("Make the window taller to see the attached files first");
            return true;
        }
        let Some(scope) = self.attach_scope() else {
            return false;
        };
        let text = self.composer.text().trim().to_owned();
        let caption = if text.is_empty() {
            None
        } else {
            match self.format_outgoing(self.composer.text()) {
                Outgoing::Rejected(reason) => {
                    self.show_toast(reason);
                    return true;
                }
                Outgoing::Emote { .. } => {
                    self.show_toast("A caption cannot be a /me action");
                    return true;
                }
                Outgoing::Notice { .. } => {
                    self.show_toast("A caption cannot be a /notice");
                    return true;
                }
                caption @ Outgoing::Text { .. } => Some(caption),
            }
        };
        let reply_to = match self.compose_mode {
            ComposeMode::Normal => None,
            ComposeMode::Edit(_) => {
                self.show_toast("Finish editing before sending files");
                return true;
            }
            ComposeMode::Reply(i) => match self.messages().get(i).and_then(|m| m.item.clone()) {
                Some(ItemRef::Event(event_id)) => Some(event_id),
                _ if self.is_demo() => None,
                _ => {
                    self.show_toast("That message has not been sent yet");
                    return true;
                }
            },
        };
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; your files and message are kept");
            return true;
        }
        // Looked at again: time has passed since the files were attached. Nothing is
        // sent unless all of it can be; the file in question keeps its place, for the
        // user to take off. Path stats run off the UI thread when async FS queries are on.
        let paths: Vec<std::path::PathBuf> = files
            .iter()
            .filter_map(|file| match &file.source {
                Source::Path(path) => Some(path.clone()),
                Source::Bytes { .. } | Source::Picked(_) => None,
            })
            .collect();
        if paths.is_empty() {
            for file in &files {
                let problem = self.size_refusal(&file.name, file.size);
                if let Some(problem) = problem.or_else(|| self.metadata_refusal(file)) {
                    self.show_toast(problem);
                    return true;
                }
            }
            self.deliver_attachments(scope, files, text, caption, reply_to);
            return true;
        }
        if let Some(pending) = &self.fs_queries.pending_send {
            if pending.scope == scope && pending.files == files {
                return true;
            }
            self.fs_queries.pending_send = None;
        }
        let (compose_edit, reply_target_event_id) = self.compose_target_snapshot();
        let id = self.fs_queries.alloc_id();
        self.fs_queries.pending_send = Some(super::fs_query::PendingSendAttachments {
            id,
            started_at: crate::time::Instant::now(),
            scope,
            files,
            text,
            caption,
            reply_to,
            composer_snapshot: self.composer.text().to_owned(),
            compose_edit,
            reply_target_event_id,
        });
        self.dispatch_fs_query(super::fs_query::FsQuery {
            id,
            kind: super::fs_query::FsQueryKind::SendAttachmentsCheck { paths },
        });
        true
    }

    /// Snapshot of edit mode and reply target event ID: avoids false aborts
    /// when back-pagination shifts `ComposeMode::Reply(index)` to a higher index for the
    /// same message.
    fn compose_target_snapshot(&self) -> (bool, Option<String>) {
        match self.compose_mode {
            ComposeMode::Normal => (false, None),
            ComposeMode::Edit(_) => (true, None),
            ComposeMode::Reply(idx) => {
                let id = self.messages().get(idx).map(|m| m.id.clone());
                (false, id)
            }
        }
    }

    pub(super) fn finish_send_attachments_check(
        &mut self,
        id: u64,
        results: Vec<Result<Chosen, String>>,
    ) {
        if self
            .fs_queries
            .pending_send
            .as_ref()
            .is_none_or(|pending| pending.id != id)
        {
            return;
        }
        let Some(pending) = self.fs_queries.pending_send.take() else {
            return;
        };
        // (A file that came back from another send meanwhile is behind them, and stays.)
        if self.attach_scope().as_ref() != Some(&pending.scope)
            || !self.attachments().starts_with(&pending.files)
            || self.conversion_refuses_send()
            || self.attach.hidden
        {
            return;
        }
        // if the user kept typing, switched to Edit, or changed the
        // reply target event while the file stat ran, never send a stale caption or wipe
        // what they typed since. Back-pagination remapping `Reply(idx)` to the same event
        // ID stays valid!
        let (now_edit, now_reply_id) = self.compose_target_snapshot();
        if self.composer.text() != pending.composer_snapshot
            || now_edit != pending.compose_edit
            || now_reply_id != pending.reply_target_event_id
        {
            self.ask_to_send_again("the files");
            self.dirty = true;
            return;
        }
        let mut results_iter = results.into_iter();
        for file in &pending.files {
            let is_voice = self.attach.voice(file).is_some();
            let problem = match &file.source {
                Source::Bytes { .. } | Source::Picked(_) => self
                    .size_refusal(&file.name, file.size)
                    .or_else(|| self.metadata_refusal(file)),
                Source::Path(_) => match results_iter.next() {
                    Some(Ok(now)) => {
                        let name = if is_voice { &file.name } else { &now.name };
                        self.size_refusal(name, now.size)
                    }
                    Some(Err(_)) if is_voice => {
                        Some("The voice message is no longer available".to_owned())
                    }
                    Some(Err(reason)) => Some(reason),
                    None => Some("Could not check the attached files".to_owned()),
                },
            };
            if let Some(problem) = problem {
                self.show_toast(problem);
                self.dirty = true;
                return;
            }
        }
        self.deliver_attachments(
            pending.scope,
            pending.files,
            pending.text,
            pending.caption,
            pending.reply_to,
        );
        self.dirty = true;
    }

    fn deliver_attachments(
        &mut self,
        scope: Scope,
        files: Vec<Chosen>,
        text: String,
        caption: Option<Outgoing>,
        reply_to: Option<String>,
    ) {
        if !self.is_demo() && !self.worker_live() {
            self.show_toast("Not connected; your files and message are kept");
            return;
        }
        // Before any of it leaves the composer.
        if on_disk(&files) && self.attach.read_from_disk() >= MAX_SENDS_OUT {
            self.show_toast(TOO_MANY_SENDS);
            return;
        }
        // Send files in exact pick order (`H3-1`, `H3-2`): contiguous in-memory runs go
        // through the send queue (`SendFiles`), while `Source::Picked` files go one at a
        // time via `app::big_upload`. A `Picked` file waits for any preceding `SendFiles`
        // run, and an in-memory run picked after a `Picked` file waits for that upload so
        // messages land in the conversation in the exact order chosen.
        let raw_text = self.composer.text().to_owned();
        if !self.is_demo() {
            if let Some(open) = self.open_index() {
                self.clear_marked_unread(open);
            }
            let mut next_caption = caption;
            let mut next_reply = reply_to;
            let mut first_group = true;
            // Chain onto any earlier queued/running `Picked` upload (and any deferred
            // in-memory run already waiting after it) in the same scope so a later Send
            // does not overtake earlier spilled or deferred files (`uploads N4`, `R3-3`).
            let mut last_upload: Option<u64> = self.last_pending_big_upload_in(&scope);
            let mut last_send: Option<u64> =
                last_upload.and_then(|id| self.last_deferred_send_after(id));
            let mut idx = 0usize;
            while idx < files.len() {
                if matches!(files[idx].source, Source::Picked(_)) {
                    let cap = next_caption.take();
                    let rep = next_reply.take();
                    let carries_text = first_group;
                    first_group = false;
                    if let Some(id) =
                        self.queue_big_upload(&scope, &files[idx], cap, rep, last_send)
                    {
                        last_upload = Some(id);
                        // A big file's caption stays the stored draft until its message
                        // is in the send queue: a page closed or reloaded meanwhile loses
                        // the file, not the text. Stored now if it is not yet, as the
                        // upload may take minutes.
                        if carries_text && !raw_text.trim().is_empty() {
                            self.save_draft_before_files();
                            self.hand_draft(
                                super::drafts::Hand::Big(id),
                                scope.clone(),
                                raw_text.clone(),
                            );
                        }
                    }
                    idx += 1;
                } else {
                    let start = idx;
                    while idx < files.len() && !matches!(files[idx].source, Source::Picked(_)) {
                        idx += 1;
                    }
                    let group: Vec<Chosen> = files[start..idx].to_vec();
                    let outgoing: Vec<crate::matrix::OutgoingFile> = group
                        .iter()
                        .map(|file| crate::matrix::OutgoingFile {
                            source: file.source.clone(),
                            voice: self.attach.voice(file).map(|voice| voice.meta()),
                        })
                        .collect();
                    let cap = next_caption.take();
                    let rep = next_reply.take();
                    let handed_text = if first_group {
                        raw_text.clone()
                    } else {
                        String::new()
                    };
                    first_group = false;
                    self.attach.sends += 1;
                    let send_id = self.attach.sends;
                    last_send = Some(send_id);
                    // Their caption stays the stored draft until the send queue holds
                    // them, also while they wait behind a big upload: stored now if it is
                    // not yet, as that, and reading and encrypting the files, may take a
                    // while, and a crash or a kill meanwhile would lose it. What comes
                    // back if none of it can be sent: the text only if it was their
                    // caption.
                    if !handed_text.trim().is_empty() {
                        self.save_draft_before_files();
                    }
                    self.hand_draft(
                        super::drafts::Hand::Files(send_id),
                        scope.clone(),
                        handed_text,
                    );
                    // One behind a big upload waits for that. One with files on the disk that
                    // the worker is not going to read at once waits there.
                    let behind = on_disk(&group) && self.attach.read_from_disk() >= SENDS_READ;
                    self.defer_small_send(
                        last_upload,
                        last_upload.is_some() || behind,
                        send_id,
                        &scope,
                        group,
                        outgoing,
                        cap,
                        rep,
                    );
                }
            }
            self.pump_big_uploads();
            self.note_queued_uploads();
            self.show_big_uploads();
        } else {
            // Demo mode: everything happens locally.
            let replied = match self.compose_mode {
                ComposeMode::Reply(i) => self
                    .messages()
                    .get(i)
                    .map(|m| (m.sender.clone(), m.body.clone())),
                ComposeMode::Normal | ComposeMode::Edit(_) => None,
            };
            for (n, file) in files.iter().enumerate() {
                let mut body = match self.attach.voice(file) {
                    Some(voice) => {
                        format!("🎤 {} · {}", file.name, crate::audio::clock(voice.duration))
                    }
                    None => format!("📎 {} · {}", file.name, human_size(file.size)),
                };
                if n == 0 && !text.is_empty() {
                    body.push('\n');
                    body.push_str(&text);
                }
                self.push_message(Message {
                    sender: OWN_NAME.to_owned(),
                    time: "now".to_owned(),
                    day: "Today".to_owned(),
                    body,
                    own: true,
                    reply_to: replied.clone().filter(|_| n == 0),
                    ..Message::default()
                });
            }
        }
        self.stop_draft_audio();
        if let Some(waiting) = self.attach.pending.get_mut(&scope) {
            // All but a file that came back while these were looked at.
            waiting.drain(..files.len().min(waiting.len()));
            if waiting.is_empty() {
                self.attach.pending.remove(&scope);
            }
        }
        // In the demo a pasted picture has been "sent" now; else it waits for the answer
        // (or in a deferred send behind a preceding big upload).
        self.sweep_attachments();
        self.composer.take();
        self.clear_completion_marks();
        self.compose_mode = ComposeMode::Normal;
        // A draft kept aside for a command is back, and still unsent, as after a message.
        self.restore_aside_draft();
        // The caption was the draft.
        self.forget_sent_draft();
        if self.timeline.detached {
            self.return_to_live();
        } else {
            self.timeline.scroll = 0;
        }
    }

    /// Dispatches a deferred `SendFiles` batch once its preceding big upload settles
    /// (`H3-2`, `uploads N1`), or at once where none does. Sends directly on `self.matrix` without
    /// passing through `send_matrix` -> `in_thread` so the batch always lands in the room or
    /// thread it was originally picked in.
    pub(super) fn dispatch_deferred_send(&mut self, item: super::big_upload::DeferredSend) {
        if self.logged_out
            || item.files.is_empty()
            || !self.rooms.iter().any(|room| room.id == item.scope.0)
        {
            // Not sent: no longer noted as waiting.
            self.forget_waiting_files(&item);
            // Its caption, held as the draft since Enter, goes back where it was written
            // (quietly after a logout; with a word only, where the room is gone).
            self.draft_not_sent(
                super::drafts::Hand::Files(item.send_id),
                "The files could not be sent",
            );
            self.sweep_attachments();
            self.on_big_upload_send_finished(item.send_id);
            return;
        }
        // Those that waited are still noted until the send queue holds them, or the worker
        // refuses them (it forgets each note then): a page closed while they are read and
        // encrypted has them told at the next start.
        let noted = match item.noted {
            true => self.big_uploads.noted_until_answered(&item),
            false => Vec::new(),
        };
        self.big_uploads.show_as_read(&item);
        let mut files = Vec::with_capacity(item.files.len());
        let mut outgoing = Vec::with_capacity(item.files.len());
        for entry in item.files {
            files.push(entry.chosen);
            outgoing.push(entry.outgoing);
        }
        let send_cmd = MatrixCmd::SendFiles {
            send: item.send_id,
            room_id: item.scope.0.clone(),
            files: outgoing,
            caption: item.caption,
            reply_to: item.reply_to,
            metadata: self.picture_metadata(),
            noted,
        };
        let command = match item.thread_root {
            Some(root) => MatrixCmd::InThread {
                root,
                command: Box::new(send_cmd),
            },
            None => send_cmd,
        };
        if let Some(matrix) = &self.matrix {
            matrix.send(command);
        }
        self.attach
            .handed
            .insert(item.send_id, Handed::new(item.scope, files));
    }

    /// How it went with the file at `at` of a send that goes on: it is in the send queue, or
    /// it was refused. That one is back in the composer it was sent from, behind whatever was
    /// attached there since, whose caption stays its own; the text there is left alone. The
    /// caption it was sent with went with the first file. One line names the first that was
    /// refused, with the reason, and counts the others.
    pub(super) fn on_file_of_send(
        &mut self,
        send: u64,
        at: usize,
        result: Result<ItemRef, String>,
    ) {
        // An answer from before a logout, or a restart that gave the files back.
        let Some(handed) = self.attach.handed.get_mut(&send) else {
            return;
        };
        let Some(file) = handed.files.get(at).cloned().flatten() else {
            return;
        };
        handed.from = handed.from.max(at.saturating_add(1));
        let scope = handed.scope.clone();
        let queued = result.as_ref().ok();
        let shown = self.big_uploads.read_file_of(send, at, queued);
        // (It may have gone out by now: the server can be quicker than this news.)
        if let Some(ItemRef::Transaction(number)) = queued
            && let ItemRef::Event(event_id) =
                self.edits.by_its_id(ItemRef::Transaction(number.clone()))
        {
            self.big_uploads.went(number, &event_id);
        }
        let refused = result.err().map(|reason| {
            let (count, first) = handed.refused.get_or_insert((0, reason));
            *count += 1;
            (*count, first.clone())
        });
        if shown {
            self.show_big_uploads();
        }
        let Some((count, first)) = refused else {
            self.queued.went_over(&scope.0);
            // (The user has asked for it to be taken out meanwhile, maybe.)
            self.too_late_to_take_out(send, at);
            // The caption is in the send queue with the first file that went: no draft any more,
            // though the others may take a while.
            self.draft_queued(super::drafts::Hand::Files(send));
            return;
        };
        self.big_uploads.told_of(send, Some(at));
        if self.logged_out {
            return;
        }
        // A room that was left meanwhile has no composer for it.
        if !self.rooms.iter().any(|room| room.id == scope.0) {
            self.show_toast(match count {
                1 => format!("{first}. It was not sent"),
                n => format!("{n} files were not sent. {first}"),
            });
            return;
        }
        self.attach.leaving_anyway = false;
        let open = self.attach_scope().as_ref() == Some(&scope);
        let waiting = self.attach.pending.entry(scope.clone()).or_default();
        // (Attached again by the user meanwhile, it is a file of theirs, and there once.)
        if !waiting.iter().any(|other| other.source == file.source) {
            waiting.push(file.clone());
            if open {
                self.note_file_back(scope, file.source);
            }
        }
        self.show_toast(match (count, open) {
            (1, true) => format!("{first}. It is back in the composer"),
            (1, false) => format!("{first}. It is back in its conversation"),
            // (Short, so that a phone's two lines hold the name and the reason as well.)
            (n, true) => format!("{n} files came back. {first}"),
            (n, false) => format!("{n} files are back in their conversation. {first}"),
        });
    }

    /// The file at `at` of `send` is being written into the send queue, or is there. The user
    /// hears that if Del was pressed on it before, and once: the next Del cancels its message.
    fn too_late_to_take_out(&mut self, send: u64, at: usize) {
        let asked = self.big_uploads.answered(send, at);
        if asked.is_some_and(|asked| self.rooms.iter().any(|room| room.id == asked)) {
            self.show_toast(TOO_LATE_TO_TAKE_OUT);
        }
    }

    /// What became of Del on the file at `at` of `send`, which was with the worker.
    pub(super) fn on_file_taken_out(&mut self, send: u64, at: usize, taken: bool) {
        if !taken {
            // (Of a file that came back meanwhile the user knows.)
            return self.too_late_to_take_out(send, at);
        }
        self.big_uploads.told_of(send, Some(at));
        // (The files of a send that is answered came back, or went.)
        let Some(handed) = self.attach.handed.get_mut(&send) else {
            return;
        };
        // Not for a room that was left meanwhile: only what is kept goes then.
        let tell = self.rooms.iter().any(|room| room.id == handed.scope.0);
        let told_of = at < handed.from;
        let Some(file) = handed.files.get_mut(at).filter(|_| !told_of) else {
            return;
        };
        let Some(file) = file.take() else {
            return;
        };
        if self.worker_crashing {
            // Its note may still be in the store: the next session is not to tell of it as lost.
            self.big_uploads.not_lost(send, &handed.scope, &file);
        }
        // Files that went stay there until the whole send is answered.
        let emptied = handed.files.iter().all(Option::is_none);
        if emptied {
            self.attach.handed.remove(&send);
        }
        self.big_uploads.take_out(send, at);
        self.file_taken_out(&file.name, emptied.then_some(send), tell);
    }

    /// `file` has just come back into the composer of `scope`, the open conversation.
    pub(super) fn note_file_back(&mut self, scope: Scope, file: Source) {
        let since = crate::time::Instant::now();
        match &mut self.attach.back {
            Some(back) if back.scope == scope => {
                back.since = since;
                back.files.push(file);
            }
            other => {
                *other = Some(FilesBack {
                    scope,
                    since,
                    files: vec![file],
                });
            }
        }
    }

    /// Before an input is dealt with: whether the user has seen by now the files that came
    /// back into the composer by themselves. Once their conversation was left they are files
    /// like any others, seen when that is opened again.
    pub(super) fn look_at_files_back(&mut self, input: super::typed::Input) {
        let Some(back) = &self.attach.back else {
            return;
        };
        if self.attach_scope().as_ref() != Some(&back.scope) || self.has_looked(back.since, input) {
            self.attach.back = None;
        }
    }

    /// The files that came back into the open conversation's composer by themselves, if the
    /// user has not had a look at them yet.
    fn files_back_unseen(&self) -> Option<&[Source]> {
        let back = self.attach.back.as_ref()?;
        (self.attach_scope().as_ref() == Some(&back.scope)).then_some(back.files.as_slice())
    }

    /// The worker could not send the first of a send's files, the one the caption (and a
    /// reply) belonged to, and so sent none: they wait again, and so does the caption,
    /// above anything written since (`App::draft_not_sent`).
    pub(super) fn on_files_not_sent(&mut self, send: u64, reason: &str) {
        self.files_back(send, &format!("{reason}. Nothing was sent"));
    }

    /// The files of `send` wait again, with their caption. The user is told `said`.
    pub(super) fn files_back(&mut self, send: u64, said: &str) {
        // While the worker crashes, the crash's rescue gives them back with the others.
        if self.worker_crashing && self.attach.is_out(send) {
            return;
        }
        self.big_uploads.told_of(send, None);
        let hand = super::drafts::Hand::Files(send);
        // Stale answers (already answered, or from before a logout) are ignored quietly
        // so they never flash an error toast over the login form.
        let Some(handed) = self.attach.handed.remove(&send) else {
            self.sweep_attachments();
            return;
        };
        if self.logged_out {
            self.sweep_attachments();
            // Forgets the caption too, quietly.
            self.give_draft_back(hand, said);
            return;
        }
        // A room that was left meanwhile has no composer for them to wait in.
        if self.rooms.iter().any(|room| room.id == handed.scope.0) {
            self.attach.leaving_anyway = false;
            let waiting = self.attach.pending.entry(handed.scope).or_default();
            for file in handed.files.into_iter().flatten() {
                if !waiting.iter().any(|other| other.source == file.source) {
                    waiting.push(file);
                }
            }
        }
        // After the files are back: a pasted picture among them stays.
        self.sweep_attachments();
        if !self.give_draft_back(hand, said) {
            self.show_toast(said);
        }
        self.on_big_upload_send_finished(send);
    }

    /// Returns any file batches that were in flight to the worker when the connection
    /// crashed or restarted back into the composer instead of silently dropping them.
    /// So are the in-memory files still waiting behind a big upload: the worker never had
    /// them, and the upload they waited for fails with the restart. Their captions come
    /// back with the texts of the other sends that were out (`give_sends_back_on_restart`).
    /// Of a send that stopped part-way as the worker crashed, only the files it did not
    /// send come back; its caption went with the first.
    pub(super) fn return_handed_files_on_restart(&mut self) -> bool {
        let mut entries: Vec<(u64, Handed)> = self.attach.handed.drain().collect();
        // The stand-ins of those that waited go.
        let had_deferred = self.big_uploads.shows_deferred();
        let deferred = self.big_uploads.take_deferred();
        entries.extend(deferred.into_iter().map(|item| {
            // Noted as waiting, as those are that waited and went to the worker.
            self.big_uploads.noted_until_answered(&item);
            let files = item.files.into_iter().map(|file| file.chosen).collect();
            (item.send_id, Handed::new(item.scope, files))
        }));
        if entries.is_empty() {
            return false;
        }
        entries.sort_by_key(|(id, _)| *id);
        let mut returned = false;
        for (send, handed) in entries {
            if self.rooms.iter().any(|room| room.id == handed.scope.0) {
                self.attach.leaving_anyway = false;
                let waiting = self.attach.pending.entry(handed.scope.clone()).or_default();
                for file in handed.files.into_iter().skip(handed.from).flatten() {
                    self.big_uploads.not_lost(send, &handed.scope, &file);
                    if !waiting.iter().any(|other| other.source == file.source) {
                        waiting.push(file);
                        returned = true;
                    }
                }
            }
        }
        self.big_uploads.forget_answers();
        self.sweep_attachments();
        if had_deferred {
            self.show_big_uploads();
        }
        returned
    }

    /// The worker has read the files of a send and needs them no more: pasted pictures
    /// that no chip shows go, once no other send is out. Their caption is in the send
    /// queue with the first of them: no draft any more.
    pub(super) fn on_files_sent(&mut self, send: u64) {
        if let Some(handed) = self.attach.handed.remove(&send) {
            // (What it told of before may be counted by now, or at the server.)
            if handed.went_untold(handed.files.len()) {
                self.queued.went_over(&handed.scope.0);
            }
            self.went_as_it_crashed(send, &handed, handed.files.len());
        }
        self.sweep_attachments();
        self.draft_queued(super::drafts::Hand::Files(send));
        self.on_big_upload_send_finished(send);
    }

    /// The files of `send` before `to` went, says the answer on it. One of them that the app
    /// was not told of went just as the worker crashed: its note may still be in the store,
    /// and the next session is not to tell of it as lost.
    fn went_as_it_crashed(&mut self, send: u64, handed: &Handed, to: usize) {
        if !self.worker_crashing {
            return;
        }
        for file in handed.files.iter().take(to).skip(handed.from).flatten() {
            self.big_uploads.not_lost(send, &handed.scope, file);
        }
    }

    /// A send stopped (the session ended) after its first files were in the send queue:
    /// those go, and their caption with the first, so it is no draft any more. The files
    /// from `from` on were not sent, and do not wait for another try: the end of a session
    /// (signed out, or the session expired) clears the composer right after. The user is
    /// told how many, to attach them again.
    pub(super) fn on_files_partly_sent(&mut self, send: u64, from: usize, reason: &str) {
        self.files_partly_back(send, from, from, |unsent, count| {
            if unsent == 1 {
                format!("{reason}: 1 of {count} files was not sent. Attach it again")
            } else {
                format!("{reason}: {unsent} of {count} files were not sent. Attach them again")
            }
        });
    }

    /// The files of `send` from `from` on were not sent, those before were; or if `went` is more,
    /// those before that may be in the send queue. `said` tells of so many out of all.
    pub(super) fn files_partly_back(
        &mut self,
        send: u64,
        from: usize,
        went: usize,
        said: impl FnOnce(usize, usize) -> String,
    ) {
        // The worker crashes: the crash's rescue gives back the files that were not
        // sent, and keeps them on disk. The caption went with the first file.
        if self.worker_crashing
            && let Some(mut handed) = self.attach.handed.remove(&send)
        {
            if handed.went_untold(went) {
                self.queued.went_over(&handed.scope.0);
            }
            self.went_as_it_crashed(send, &handed, from);
            handed.from = from;
            self.attach.handed.insert(send, handed);
            self.draft_queued(super::drafts::Hand::Files(send));
            return;
        }
        let Some(handed) = self.attach.handed.remove(&send) else {
            self.sweep_attachments();
            return;
        };
        self.big_uploads.told_of(send, None);
        if handed.went_untold(went) {
            self.queued.went_over(&handed.scope.0);
        }
        self.draft_queued(super::drafts::Hand::Files(send));
        let count = handed.files.iter().flatten().count();
        // Not after a logout (the user knows), nor for a room that was left meanwhile.
        let tell = !self.logged_out && self.rooms.iter().any(|room| room.id == handed.scope.0);
        // Their files are let go, pasted pictures among them.
        self.sweep_attachments();
        // How many were not sent, not how many went: one before `from` that could not be
        // sent was told of on its own, and is back in the composer already.
        let unsent = handed.files.iter().skip(from).flatten().count();
        if tell && unsent > 0 {
            self.show_toast(said(unsent, count));
        }
        // The send is settled: a big upload picked after its files may start.
        self.on_big_upload_send_finished(send);
    }
}

/// Catches duplicate browser picks even when one or both copies spilled past the in-memory
/// batch budget to `Source::Picked` (`H3-8`).
fn same_picked_attachment(a: &Chosen, b: &Chosen) -> bool {
    if a.name != b.name || a.size != b.size {
        return false;
    }
    match (&a.source, &b.source) {
        (Source::Picked(pa), Source::Picked(pb)) => pa.last_modified() == pb.last_modified(),
        (Source::Picked(_), Source::Bytes { .. }) | (Source::Bytes { .. }, Source::Picked(_)) => {
            true
        }
        _ => false,
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
crate::app::fresh::fields!(AttachState {
    pending,
    stash,
    handed,
    back,
    sends,
    limit,
    hidden,
    pasted,
    voices,
    reading,
    readings,
    reading_files,
    reload_asked,
    leaving_anyway,
    session,
    paste_request,
    conversions,
    transcode_starts,
    converted,
    conversion_ids,
    video_found,
});

#[cfg(test)]
pub(super) mod tests {
    use std::path::PathBuf;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::action::Action;
    use crate::input::{InputEvent, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
    use crate::matrix::{MatrixEvent, MatrixHandle};
    use crate::model::Room;
    use crate::time::given::GivenClock;
    use crate::upload::tests::Scratch;

    fn key(code: KeyCode) -> InputEvent {
        InputEvent::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_event(key(KeyCode::Char(c)));
        }
    }

    fn remote(id: &str, body: &str) -> Message {
        Message {
            id: id.to_owned(),
            item: Some(ItemRef::Event(format!("${id}"))),
            sender: "ann".to_owned(),
            body: body.to_owned(),
            ..Message::default()
        }
    }

    /// Connected, with two rooms, the first one open.
    fn connected() -> (App, UnboundedReceiver<MatrixCmd>) {
        let mut app = App::demo();
        let (handle, commands) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        let mut alpha = Room::new("!a", "Alpha", RoomKind::Room);
        alpha.messages = vec![remote("one", "first"), remote("two", "second")];
        app.rooms = vec![alpha, Room::new("!b", "Beta", RoomKind::Room)];
        app.active = 0;
        (app, commands)
    }

    type Sent = (String, Vec<PathBuf>, Option<Outgoing>, Option<String>);

    /// The file commands sent so far; anything else sent is forgotten.
    fn sent(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<Sent> {
        let mut seen = Vec::new();
        while let Ok(command) = commands.try_recv() {
            // From a thread the command arrives wrapped; one test looks at that itself.
            let command = match command {
                MatrixCmd::InThread { command, .. } => *command,
                command => command,
            };
            if let MatrixCmd::SendFiles {
                room_id,
                files,
                caption,
                reply_to,
                ..
            } = command
            {
                let files = files
                    .into_iter()
                    .map(|file| file.source.path().expect("a file on disk").to_owned())
                    .collect();
                seen.push((room_id, files, caption, reply_to));
            }
        }
        seen
    }

    fn toast(app: &App) -> &str {
        app.toast.as_ref().map_or("", |(text, _)| text.as_str())
    }

    fn paths(app: &App) -> Vec<PathBuf> {
        app.attachments()
            .iter()
            .map(|file| file.path().expect("a file on disk").to_owned())
            .collect()
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| crate::ui::draw(frame, app)).unwrap();
        format!("{}", terminal.backend())
    }

    fn find(screen: &str, needle: &str) -> (u16, u16) {
        for (row, line) in screen.lines().enumerate() {
            // Each row is printed in quotes; columns are counted in cells.
            if let Some(at) = line.find(needle) {
                let column = crate::text::width(&line[..at]) - 1;
                return (column as u16, row as u16);
            }
        }
        panic!("{needle:?} is not on the screen:\n{screen}");
    }

    fn click(column: u16, row: u16) -> InputEvent {
        InputEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    #[test]
    fn a_pasted_path_becomes_a_chip_and_enter_sends_it_with_the_caption() {
        let scratch = Scratch::new("app-paste");
        let notes = scratch.file("notes.txt", b"hello");
        let photo = scratch.file("my photo.png", &[0; 1500]);
        let (mut app, mut commands) = connected();
        type_text(&mut app, "look at **this**");

        // Dropped from a file manager while the room list has the focus.
        app.perform(Action::Focus(Pane::Sidebar));
        app.on_event(InputEvent::Paste(format!(
            "{}\n'{}'\n",
            notes.display(),
            photo.display()
        )));
        assert_eq!(paths(&app), [notes.clone(), photo.clone()]);
        assert_eq!(app.focus, Pane::Composer);
        // Not typed out, not put into the room filter, and nothing sent by itself.
        assert_eq!(app.composer.text(), "look at **this**");
        assert_eq!(app.sidebar.filter, "");
        assert!(sent(&mut commands).is_empty());
        let shown = screen(&mut app, 80, 24);
        assert!(shown.contains("📎 notes.txt · 5 B"), "{shown}");
        assert!(shown.contains("📎 my photo.png · 1.5 kB"), "{shown}");

        app.on_event(key(KeyCode::Enter));
        let commands = sent(&mut commands);
        let [(room, files, caption, reply_to)] = commands.as_slice() else {
            panic!("expected one command, got {}", commands.len());
        };
        assert_eq!(room, "!a");
        assert_eq!(files, &[notes, photo]);
        assert_eq!(
            caption,
            &Some(Outgoing::Text {
                plain: "look at **this**".into(),
                html: Some("look at <strong>this</strong>".into()),
                mentions: None,
            })
        );
        assert_eq!(reply_to, &None);
        // The composer is free again.
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
    }

    #[test]
    fn a_paste_that_is_not_only_files_is_text() {
        let scratch = Scratch::new("app-text");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        for paste in [
            "just words".to_owned(),
            format!("see {}", notes.display()),
            format!("{}/missing.txt", scratch.0.display()),
            scratch.0.display().to_string(),
        ] {
            app.composer.take();
            app.on_event(InputEvent::Paste(paste.clone()));
            assert_eq!(app.composer.text(), paste);
            assert!(app.attachments().is_empty());
        }
        // Without files waiting, Enter sends the text as a message, as ever.
        app.composer.set_text("just words");
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert!(app.composer.is_empty());

        // A path pasted into a popup's field is text for that field.
        app.perform(Action::OpenSettings);
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert!(app.attachments().is_empty());
    }

    #[test]
    fn the_browsers_emoji_window_shows_the_caption_of_files_and_adds_to_it() {
        let scratch = Scratch::new("app-emoji-caption");
        let photo = scratch.file("photo.png", &[0; 1500]);
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(photo.display().to_string()));
        assert_eq!(paths(&app), [photo]);
        type_text(&mut app, "at the lake ");
        app.set_platform(crate::platform::Platform::Browser);
        app.perform(Action::OpenEmoji);
        let line = app.browser_emoji_state().unwrap().draft().unwrap();
        assert_eq!(
            (line.before.as_str(), line.after.as_str()),
            ("at the lake ", "")
        );
        let state = app.browser_emoji_state().unwrap();
        let (index, rev) = (state.selected, state.rev);
        app.emoji_pick_at(index, rev, true);
        let line = app.browser_emoji_state().unwrap().draft().unwrap();
        assert_eq!(line.before, "at the lake 😀");
        app.emoji_close();
        app.on_event(key(KeyCode::Enter));
        let commands = sent(&mut commands);
        let [(_, _, caption, _)] = commands.as_slice() else {
            panic!("expected one command, got {}", commands.len());
        };
        assert!(matches!(
            caption,
            Some(Outgoing::Text { plain, .. }) if plain == "at the lake 😀"
        ));
    }

    #[test]
    fn files_without_a_caption_and_as_a_reply() {
        let scratch = Scratch::new("app-reply");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        app.on_event(key(KeyCode::Enter));
        let first = sent(&mut commands);
        assert_eq!(first.len(), 1);
        assert_eq!((&first[0].2, &first[0].3), (&None, &None));

        // Replying to "second": the file goes out as the reply.
        app.timeline.selected = Some(1);
        app.perform(Action::Reply);
        assert_eq!(app.compose_mode, ComposeMode::Reply(1));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "here");
        app.on_event(key(KeyCode::Enter));
        let second = sent(&mut commands);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].3.as_deref(), Some("$two"));
        assert_eq!(app.compose_mode, ComposeMode::Normal);

        // A /me action or an unknown command is no caption; everything stays.
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        for (text, reason) in [
            ("/me waves", "A caption cannot be a /me action"),
            ("/notice status", "A caption cannot be a /notice"),
            ("/nosuch thing", "Unknown command /nosuch"),
        ] {
            app.composer.set_text(text);
            app.on_event(key(KeyCode::Enter));
            assert!(toast(&app).starts_with(reason), "{}", toast(&app));
            assert_eq!(app.composer.text(), text);
            assert_eq!(app.attachments().len(), 1);
        }
        assert!(sent(&mut commands).is_empty());
    }

    #[test]
    fn chips_come_off_by_click_backspace_and_ctrl_c() {
        let scratch = Scratch::new("app-remove");
        let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| scratch.file(name, b"x"))
            .collect();
        let (mut app, mut commands) = connected();
        let all = files
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(" ");
        app.on_event(InputEvent::Paste(all.clone()));
        assert_eq!(paths(&app), files);
        // The same file twice is one chip.
        app.on_event(InputEvent::Paste(files[0].display().to_string()));
        assert_eq!(app.attachments().len(), 3);
        assert_eq!(toast(&app), "a.txt is already attached");

        // The ✕ of the middle one.
        let shown = screen(&mut app, 80, 24);
        let (name, row) = find(&shown, "b.txt");
        let line = shown.lines().nth(row as usize).unwrap();
        let close = crate::text::width(&line[..line.find('✕').unwrap()]) as u16 - 1;
        assert!(close > name);
        app.on_event(click(close, row));
        assert_eq!(paths(&app), [files[0].clone(), files[2].clone()]);

        // Backspace edits the text first; in an empty message it takes the last file.
        type_text(&mut app, "ab");
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(app.composer.text(), "a");
        assert_eq!(app.attachments().len(), 2);
        app.on_event(key(KeyCode::Backspace));
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(paths(&app), [files[0].clone()]);

        // Ctrl-C clears the draft and what is attached to it.
        app.on_event(InputEvent::Paste(all));
        type_text(&mut app, "caption");
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(app.composer.is_empty());
        assert!(app.attachments().is_empty());
        assert!(sent(&mut commands).is_empty());
        // With nothing left, Enter does nothing.
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
    }

    #[test]
    fn files_larger_than_the_server_accepts_are_refused() {
        let scratch = Scratch::new("app-limit");
        let small = scratch.file("small.bin", &[0; 900]);
        let big = scratch.file("big.bin", &[0; 2500]);
        let (mut app, mut commands) = connected();
        app.on_matrix(MatrixEvent::UploadLimit(1000));

        app.on_event(InputEvent::Paste(format!(
            "{} {}",
            small.display(),
            big.display()
        )));
        assert_eq!(paths(&app), std::slice::from_ref(&small));
        assert_eq!(
            toast(&app),
            "big.bin is too large: 2.5 kB, the server takes up to 1.0 kB"
        );
        app.composer.set_text(&format!("/upload {}", big.display()));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.attachments().len(), 1);
        assert!(toast(&app).starts_with("big.bin is too large: 2.5 kB"));
        // The command stays, to be corrected.
        assert!(app.composer.text().starts_with("/upload "));
        app.composer.take();

        // The file grew after it was attached: refused when sending, and kept.
        std::fs::write(&small, [0; 1200]).unwrap();
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert!(toast(&app).starts_with("small.bin is too large: 1.2 kB"));
        assert_eq!(app.attachments().len(), 1);
        // Gone altogether: the same.
        std::fs::remove_file(&small).unwrap();
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert_eq!(toast(&app), "small.bin does not exist");
        assert_eq!(app.attachments().len(), 1);
    }

    #[test]
    fn the_upload_command_with_tab_completion_keeps_the_draft() {
        let clock = crate::time::given::GivenClock::start();
        let scratch = Scratch::new("app-command");
        let cat = scratch.file("photos/cat picture.png", b"12345");
        scratch.file("photos/car.png", b"1");
        let dir = scratch.0.display().to_string();
        let (mut app, mut commands) = connected();
        type_text(&mut app, "my caption");

        // Alt-A puts the draft aside for the command.
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::ALT,
        )));
        assert_eq!(app.composer.text(), "/upload ");
        type_text(&mut app, &format!("{dir}/ph"));
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), format!("/upload {dir}/photos/"));
        assert_eq!(app.focus, Pane::Composer);
        // Two candidates: completed as far as they agree, and both named.
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), format!("/upload {dir}/photos/ca"));
        assert_eq!(toast(&app), "car.png  cat picture.png");
        type_text(&mut app, "t");
        app.on_event(key(KeyCode::Tab));
        assert_eq!(
            app.composer.text(),
            format!("/upload {dir}/photos/cat picture.png")
        );
        type_text(&mut app, "x");
        app.on_event(key(KeyCode::Tab));
        assert_eq!(toast(&app), "No file or folder matches");
        app.on_event(key(KeyCode::Backspace));

        // Enter attaches (it does not send) and the draft is back as the caption.
        app.on_event(key(KeyCode::Enter));
        assert_eq!(paths(&app), std::slice::from_ref(&cat));
        assert_eq!(app.composer.text(), "my caption");
        assert!(sent(&mut commands).is_empty());
        // (Another press, and not the same one held down.)
        clock.pass(crate::verify::GUARD);
        app.on_event(key(KeyCode::Enter));
        let commands_sent = sent(&mut commands);
        assert_eq!(commands_sent.len(), 1);
        assert_eq!(commands_sent[0].1, [cat]);
        assert!(matches!(
            &commands_sent[0].2,
            Some(Outgoing::Text { plain, .. }) if plain == "my caption"
        ));

        // Mistakes are explained and the command stays; Esc gives it up.
        type_text(&mut app, "draft");
        app.perform(Action::Attach);
        app.on_event(key(KeyCode::Enter));
        assert!(toast(&app).contains("needs the path"));
        type_text(&mut app, &dir);
        app.on_event(key(KeyCode::Enter));
        assert!(toast(&app).contains("is a folder"));
        assert!(app.composer.text().starts_with("/upload "));
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "draft");
        assert!(app.attachments().is_empty());
        // `/file` is the same command, and Tab after the bare name adds the space.
        app.composer.set_text("/file");
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), "/file ");
        // Anywhere else Tab still moves between the panes.
        app.composer.set_text("words");
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.focus, Pane::Sidebar);
        assert!(sent(&mut commands).is_empty());
    }

    #[test]
    fn chips_stay_with_their_room_and_editing_takes_no_files() {
        let scratch = Scratch::new("app-rooms");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert_eq!(app.attachments().len(), 1);

        app.open_room(1);
        assert!(app.attachments().is_empty());
        type_text(&mut app, "hi");
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        app.open_room(0);
        assert_eq!(paths(&app), std::slice::from_ref(&notes));

        // While a message is being edited, a path is text and Alt-A is refused.
        app.clear_attachments();
        let mut own = remote("mine", "typo");
        own.own = true;
        app.rooms[0].messages.push(own);
        app.timeline.selected = Some(2);
        app.perform(Action::Edit);
        assert!(matches!(app.compose_mode, ComposeMode::Edit(2)));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert!(app.attachments().is_empty());
        assert!(app.composer.text().ends_with("notes.txt"));
        app.perform(Action::Attach);
        assert_eq!(toast(&app), "Finish editing before attaching a file");

        // Logging out forgets files that were waiting.
        app.perform(Action::CancelCompose);
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert_eq!(app.attachments().len(), 1);
        app.on_matrix(MatrixEvent::NeedLogin { reason: None });
        app.modal = None;
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        assert!(app.attachments().is_empty());
        assert_eq!(app.attach.limit, None);
    }

    #[test]
    fn the_paperclip_and_the_demo() {
        let scratch = Scratch::new("app-demo");
        let notes = scratch.file("notes.txt", b"hello");
        let mut app = App::demo();
        let shown = screen(&mut app, 100, 30);
        let (column, row) = find(&shown, "📎");
        app.on_event(click(column, row));
        assert_eq!(app.composer.text(), "/upload ");
        type_text(&mut app, &notes.display().to_string());
        app.on_event(key(KeyCode::Enter));
        assert_eq!(app.attachments().len(), 1);
        type_text(&mut app, "for you");
        let before = app.rooms[0].messages.len();
        app.on_event(key(KeyCode::Enter));
        let messages = &app.rooms[0].messages;
        assert_eq!(messages.len(), before + 1);
        assert_eq!(messages[before].body, "📎 notes.txt · 5 B\nfor you");
        assert!(app.attachments().is_empty());
    }

    #[test]
    fn chips_on_screen() {
        let mut app = App::demo();
        let room = app.rooms[0].id.clone();
        let file = |name: &str, size: u64| Chosen {
            source: Source::Path(PathBuf::from(format!("/nowhere/{name}"))),
            name: name.to_owned(),
            size,
        };
        let room = (room, None);
        app.attach.pending.insert(
            room.clone(),
            vec![
                file("holiday.jpg", 1_234_567),
                file(
                    "a rather long file name that will not fit into a narrow window.pdf",
                    88,
                ),
            ],
        );
        insta::assert_snapshot!("chips", screen(&mut app, 70, 14));
        app.composer.insert("With a caption");
        app.timeline.selected = Some(1);
        app.compose_mode = ComposeMode::Reply(1);
        app.attach.pending.get_mut(&room).unwrap().extend([
            file("three.txt", 3),
            file("four.txt", 4),
            file("five.txt", 5),
        ]);
        insta::assert_snapshot!("chips_many", screen(&mut app, 70, 16));
        // Nothing breaks when there is no room for them.
        for (width, height) in [(1, 1), (10, 4), (20, 6), (30, 3), (61, 5)] {
            screen(&mut app, width, height);
        }
    }

    #[test]
    fn nothing_is_pasted_behind_the_help_or_the_picture_viewer() {
        let scratch = Scratch::new("app-covered");
        let notes = scratch.file("notes.txt", b"hello");
        let mut app = App::demo();
        app.perform(Action::ToggleHelp);
        for paste in [notes.display().to_string(), "words".to_owned()] {
            app.on_event(InputEvent::Paste(paste));
            assert!(app.attachments().is_empty());
            assert!(app.composer.is_empty());
        }
        app.perform(Action::ToggleHelp);

        // The demo's picture, opened in the viewer.
        app.open_room(4);
        assert!(app.open_image(1));
        assert!(app.images.viewer_open());
        let focus = app.focus;
        for paste in [notes.display().to_string(), "words".to_owned()] {
            app.on_event(InputEvent::Paste(paste));
            assert!(app.attachments().is_empty());
            assert!(app.composer.is_empty());
            assert_eq!(app.focus, focus);
        }
        // Closed again, a drop attaches as ever.
        app.images.close_viewer();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert_eq!(app.attachments().len(), 1);
    }

    #[test]
    fn files_and_upload_drafts_stay_with_their_room_or_thread() {
        let scratch = Scratch::new("app-thread");
        let in_room = scratch.file("room.txt", b"r");
        let in_thread = scratch.file("thread.txt", b"t");
        let (mut app, mut commands) = connected();

        // Attached in the room, with an `/upload` command begun over a draft.
        app.on_event(InputEvent::Paste(in_room.display().to_string()));
        type_text(&mut app, "room draft");
        app.perform(Action::Attach);
        assert_eq!(app.composer.text(), "/upload ");

        // The thread shows none of it, and Enter there sends no file.
        app.open_thread(0);
        assert!(app.thread_open());
        assert!(app.attachments().is_empty());
        assert!(!screen(&mut app, 80, 24).contains("room.txt"));
        type_text(&mut app, "thread words");
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());

        // Attached in the thread; its own `/upload` draft is its own.
        app.on_event(InputEvent::Paste(in_thread.display().to_string()));
        assert_eq!(paths(&app), std::slice::from_ref(&in_thread));
        type_text(&mut app, "thread draft");
        app.perform(Action::Attach);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "thread draft");

        // Back in the room: its file, its command, and its draft behind that.
        app.close_thread();
        assert_eq!(paths(&app), std::slice::from_ref(&in_room));
        assert!(!screen(&mut app, 80, 24).contains("thread.txt"));
        assert_eq!(app.composer.text(), "/upload ");
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "room draft");
        while commands.try_recv().is_ok() {}
        app.on_event(key(KeyCode::Enter));
        // Not wrapped: it goes to the room.
        let Ok(MatrixCmd::SendFiles { files, .. }) = commands.try_recv() else {
            panic!("the room's file was not sent to the room");
        };
        assert_eq!(files, std::slice::from_ref(&in_room));
        assert!(app.attachments().is_empty());

        // The thread still has its file, and sends it into the thread.
        app.open_thread(0);
        assert_eq!(paths(&app), std::slice::from_ref(&in_thread));
        while commands.try_recv().is_ok() {}
        app.composer.take();
        app.on_event(key(KeyCode::Enter));
        let Ok(MatrixCmd::InThread { root, command }) = commands.try_recv() else {
            panic!("the files were not sent into the thread");
        };
        assert_eq!(root, "$one");
        let MatrixCmd::SendFiles { files, .. } = *command else {
            panic!("not a file command");
        };
        assert_eq!(files, std::slice::from_ref(&in_thread));
        app.close_thread();
        assert!(app.attachments().is_empty());
    }

    #[test]
    fn files_that_are_not_on_screen_are_not_sent() {
        let scratch = Scratch::new("app-short");
        let files: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt"]
            .iter()
            .map(|name| scratch.file(name, b"x"))
            .collect();
        let (mut app, mut commands) = connected();
        for file in &files {
            app.on_event(InputEvent::Paste(file.display().to_string()));
        }

        // One row for three files: the first by name, the others counted.
        let shown = screen(&mut app, 80, 5);
        assert!(shown.contains("📎 a.txt  +2 more"), "{shown}");
        assert!(!app.attach.hidden);

        // No row at all: Enter and ShellCommand::Submit both stay enabled and show the
        // same toast explaining why the attachments are not sent yet (L4).
        let shown = screen(&mut app, 80, 4);
        assert!(!shown.contains("a.txt"), "{shown}");
        assert!(app.attach.hidden);
        assert!(app.text_focus().unwrap().submit_enabled());
        app.on_event(InputEvent::Shell(crate::input::ShellCommand::Submit));
        assert!(sent(&mut commands).is_empty());
        assert!(toast(&app).starts_with("Make the window taller"));
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert!(toast(&app).starts_with("Make the window taller"));
        assert_eq!(app.attachments().len(), 3);

        // Tall enough again, it goes.
        screen(&mut app, 80, 24);
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
    }

    #[test]
    fn ctrl_c_drops_and_edits_around_the_upload_command() {
        let scratch = Scratch::new("app-edges");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        let ctrl_c = || InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));

        // Ctrl-C on an `/upload` command forgets the draft that was put aside for it.
        type_text(&mut app, "old draft");
        app.perform(Action::Attach);
        app.on_event(ctrl_c());
        assert!(app.composer.is_empty());
        app.perform(Action::Attach);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.composer.text(), "");

        // A file dropped while the command is being typed answers it.
        type_text(&mut app, "caption");
        app.perform(Action::Attach);
        type_text(&mut app, "/some/where");
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert_eq!(app.attachments().len(), 1);
        assert_eq!(app.composer.text(), "caption");
        app.composer.take();

        // An edit is sent as an edit although a file is waiting, and Tab and Esc
        // mean what they always mean while editing.
        let mut own = remote("mine", "typo");
        own.own = true;
        app.rooms[0].messages.push(own);
        app.timeline.selected = Some(2);
        app.perform(Action::Edit);
        app.composer.set_text("fixed");
        while commands.try_recv().is_ok() {}
        app.on_event(key(KeyCode::Enter));
        assert!(matches!(commands.try_recv(), Ok(MatrixCmd::Edit { .. })));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.attachments().len(), 1);
        app.timeline.selected = Some(2);
        app.perform(Action::Edit);
        app.composer.set_text("/upload ");
        app.on_event(key(KeyCode::Tab));
        assert_eq!(app.composer.text(), "/upload ");
        app.set_focus(Pane::Composer);
        app.on_event(key(KeyCode::Esc));
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert!(sent(&mut commands).is_empty());

        // A message that is a file cannot be edited (its text is not the message).
        let mut file = remote("file", "📎 report.pdf · 1 kB");
        file.own = true;
        file.file = Some(crate::model::Attachment {
            key: "mxc://example.org/report".to_owned(),
            name: "report.pdf".to_owned(),
            size: Some(1000),
            kind: crate::model::MediaKind::File,
            source: Box::new(matrix_sdk::ruma::events::room::MediaSource::Plain(
                matrix_sdk::ruma::OwnedMxcUri::from("mxc://example.org/report"),
            )),
            audio: None,
            mime: None,
            gif_loop: false,
        });
        app.rooms[0].messages.push(file);
        app.timeline.selected = Some(3);
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(toast(&app), "This message cannot be edited");
    }

    /// Ctrl-C while an earlier message is being edited gives up the edit, as Esc
    /// does: the draft put aside for it comes back with the files waiting with it.
    /// Ctrl-C on that draft then clears both.
    #[test]
    fn ctrl_c_on_an_edit_keeps_the_drafts_files() {
        let scratch = Scratch::new("app-edit-files");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        let ctrl_c = || InputEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "caption");
        let mut own = remote("mine", "typo");
        own.own = true;
        app.rooms[0].messages.push(own);
        app.timeline.selected = Some(2);
        app.perform(Action::Edit);
        assert_eq!(app.compose_mode, ComposeMode::Edit(2));
        assert_eq!(app.composer.text(), "typo");
        app.on_event(ctrl_c());
        assert_eq!(app.compose_mode, ComposeMode::Normal);
        assert_eq!(app.composer.text(), "caption");
        assert_eq!(paths(&app), std::slice::from_ref(&notes));
        app.on_event(ctrl_c());
        assert!(app.composer.is_empty());
        assert!(app.attachments().is_empty());
        assert!(sent(&mut commands).is_empty());
    }

    #[test]
    fn an_invitation_takes_no_files() {
        let scratch = Scratch::new("app-invite");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.rooms[0].kind = RoomKind::Invite;
        // A path is text there, and the command and the key say why not.
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        assert!(app.attachments().is_empty());
        assert_eq!(app.composer.text(), notes.display().to_string());
        app.composer.take();
        app.perform(Action::Attach);
        assert!(app.composer.is_empty());
        assert_eq!(toast(&app), "Accept the invitation first");
        app.composer
            .set_text(&format!("/upload {}", notes.display()));
        app.on_event(key(KeyCode::Enter));
        assert!(app.attachments().is_empty());
        assert!(sent(&mut commands).is_empty());
    }

    /// A send stopped after its first file was in the send queue (the session ended):
    /// the files after it were not sent, and the user is told how many, to attach them
    /// again; the caption (gone with the first) does not come back. Not how many went:
    /// one between that could not be sent did not (it was reported on its own), and was
    /// counted. Before, they were put back and said to wait to be sent again, which the
    /// end of the session undid at once: it clears the composer.
    #[test]
    fn files_not_reached_when_a_send_stopped_are_told_as_not_sent() {
        let scratch = Scratch::new("app-partly");
        let one = scratch.file("one.txt", b"one");
        let two = scratch.file("two.txt", b"two");
        let three = scratch.file("three.txt", b"three");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(format!(
            "{}\n{}\n{}",
            one.display(),
            two.display(),
            three.display()
        )));
        type_text(&mut app, "the caption");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        assert!(app.attachments().is_empty() && app.composer.is_empty());

        app.on_matrix(MatrixEvent::FilesPartlySent {
            send: app.attach.last_send(),
            from: 1,
            reason: "The connection stopped before it was sent".to_owned(),
        });
        assert!(paths(&app).is_empty());
        assert_eq!(app.composer.text(), "");
        assert_eq!(
            toast(&app),
            "The connection stopped before it was sent: 2 of 3 files were not sent. Attach \
             them again"
        );

        // Stopped at the third, the second could not be sent: one went, one was not
        // sent.
        app.on_event(InputEvent::Paste(format!(
            "{}\n{}\n{}",
            one.display(),
            two.display(),
            three.display()
        )));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        app.on_matrix(MatrixEvent::FilesPartlySent {
            send: app.attach.last_send(),
            from: 2,
            reason: "The connection stopped before it was sent".to_owned(),
        });
        assert_eq!(
            toast(&app),
            "The connection stopped before it was sent: 1 of 3 files was not sent. Attach it \
             again"
        );
    }

    /// The session ended while a file was put into the send queue: what is not known is not
    /// claimed, and the user is told to look before it is sent again.
    #[test]
    fn a_file_that_may_have_been_sent_is_not_said_to_be_lost() {
        let scratch = Scratch::new("app-unsure");
        let names = ["one.txt", "two.txt", "three.txt"];
        let files = names.map(|name| scratch.file(name, b"hello"));
        let (mut app, mut commands) = connected();
        let mut send = |app: &mut App| {
            let all = files.each_ref().map(|path| path.display().to_string());
            app.on_event(InputEvent::Paste(all.join("\n")));
            type_text(app, "the caption");
            app.on_event(key(KeyCode::Enter));
            assert_eq!(sent(&mut commands).len(), 1);
            app.attach.last_send()
        };
        for (from, says) in [
            (
                1,
                "2 of 3 files were not sent, but the first of them may have been. Look before \
                 you attach them again",
            ),
            (
                2,
                "It is not known whether the last of 3 files was sent. Look before you attach \
                 it again",
            ),
        ] {
            let send = send(&mut app);
            app.on_matrix(MatrixEvent::FilesUnsure { send, from });
            assert_eq!(toast(&app), says);
            assert!(paths(&app).is_empty() && app.composer.is_empty());
            assert!(!app.sends_out());
        }
        let send = send(&mut app);
        app.on_matrix(MatrixEvent::FilesUnsure { send, from: 0 });
        assert_eq!(
            toast(&app),
            "It is not known whether this was sent. Look before you send it again: the text is \
             back in the composer"
        );
        assert_eq!(app.composer.text(), "the caption");
        assert_eq!(paths(&app).len(), 3);
        assert!(!app.sends_out());
    }

    /// Files sent before a logout are numbered apart from those sent after it: a late
    /// answer from the session that ended never gives back the next session's files or
    /// caption. Before, the numbers started again at a logout.
    #[test]
    fn a_late_answer_from_before_a_logout_never_takes_the_next_sessions_files() {
        let scratch = Scratch::new("app-sends-logout");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "before");
        app.on_event(key(KeyCode::Enter));
        let before = app.attach.last_send();
        app.reset_session();
        // Signed in again.
        app.logged_out = false;
        app.rooms = vec![Room::new("!a", "Alpha", RoomKind::Room)];
        app.active = 0;
        app.perform(Action::Focus(crate::action::Pane::Composer));
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "after");
        app.on_event(key(KeyCode::Enter));
        assert_ne!(app.attach.last_send(), before);
        assert_eq!(sent(&mut commands).len(), 2);
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: before,
            reason: "The connection stopped before it was sent".to_owned(),
        });
        assert_eq!(app.composer.text(), "");
        assert!(app.attachments().is_empty());
        assert!(app.sends_out());
    }

    /// The caption of files is stored as the draft before they are handed to the worker,
    /// though it was typed a moment ago: reading and encrypting them may take a while.
    /// Before, it was stored only after a pause in typing, so a crash or a kill
    /// meanwhile lost it.
    #[test]
    fn the_caption_of_files_is_stored_before_they_go() {
        let scratch = Scratch::new("app-caption-stored");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "the caption");
        app.on_event(key(KeyCode::Enter));
        let order: Vec<String> = std::iter::from_fn(|| commands.try_recv().ok())
            .map(|command| command.describe())
            .filter(|seen| seen.starts_with("SaveDraft") || seen.starts_with("SendFiles"))
            .collect();
        assert_eq!(order, ["SaveDraft(!a, 11 bytes)", "SendFiles(!a, 1 files)"]);
    }

    #[test]
    fn files_the_worker_could_not_send_come_back() {
        let scratch = Scratch::new("app-back");
        let notes = scratch.file("notes.txt", b"hello");
        let other = scratch.file("other.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(format!(
            "{}\n{}",
            notes.display(),
            other.display()
        )));
        type_text(&mut app, "the caption");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        assert!(app.attachments().is_empty() && app.composer.is_empty());

        app.on_matrix(MatrixEvent::FilesNotSent {
            send: app.attach.last_send(),
            reason: "notes.txt does not exist".to_owned(),
        });
        assert_eq!(
            toast(&app),
            "notes.txt does not exist. Nothing was sent: the text is back in the composer"
        );
        assert_eq!(paths(&app), [notes.clone(), other.clone()]);
        assert_eq!(app.composer.text(), "the caption");
        // Only once, and never over something written since.
        app.composer.set_text("new words");
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: app.attach.last_send(),
            reason: "again".to_owned(),
        });
        assert_eq!(app.composer.text(), "new words");
        assert_eq!(app.attachments().len(), 2);

        // Reported while another room is open: the files wait where they were.
        app.composer.take();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        app.open_room(1);
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: app.attach.last_send(),
            reason: "no".to_owned(),
        });
        assert!(app.attachments().is_empty() && app.composer.is_empty());
        app.open_room(0);
        assert_eq!(app.attachments().len(), 2);
    }

    /// A send out from an old room whose new room is joined keeps that room listed until
    /// it is answered: a failed send gives its file back to the room's waiting files,
    /// which keep it listed too; once a send of them is done, the room leaves the list.
    #[test]
    fn a_send_out_from_a_replaced_room_keeps_it_listed_until_it_is_done() {
        use crate::matrix::{RoomCategory, RoomSummary};
        use crate::replaced::Lineage;

        let summary = |id: &str, name: &str, lineage: Lineage| RoomSummary {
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
            encrypted: false,
            call_participants: 0,
            lineage,
        };
        // Beta, joined, continues Alpha.
        let replaced = || {
            MatrixEvent::Rooms(vec![
                summary(
                    "!a",
                    "Alpha",
                    Lineage {
                        tombstoned: true,
                        successor: Some("!b".to_owned()),
                        ..Lineage::default()
                    },
                ),
                summary(
                    "!b",
                    "Beta",
                    Lineage {
                        predecessor: Some("!a".to_owned()),
                        ..Lineage::default()
                    },
                ),
            ])
        };
        let at = |app: &App, id: &str| app.rooms.iter().position(|room| room.id == id);
        let alpha: Scope = ("!a".to_owned(), None);
        let scratch = Scratch::new("app-replaced-send");
        let photo = scratch.file("photo.png", &[0; 1500]);
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(photo.display().to_string()));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        let send = app.attach.last_send();

        // The replacement comes while it is out, and the new room is opened.
        app.on_matrix(replaced());
        let beta = at(&app, "!b").expect("the new room");
        app.open_room(beta);
        app.on_tick();
        app.on_matrix(replaced());
        assert!(at(&app, "!a").is_some());

        // It fails: the picture is back with the old room, which stays listed.
        app.on_matrix(MatrixEvent::FilesNotSent {
            send,
            reason: "no".to_owned(),
        });
        assert!(at(&app, "!a").is_some());
        assert_eq!(app.attach.files(Some(&alpha)).len(), 1);
        app.on_tick();
        app.on_matrix(replaced());
        assert!(at(&app, "!a").is_some());

        // Sent again from there, the new room opened: listed until it is done.
        let alpha_at = at(&app, "!a").unwrap();
        app.open_room(alpha_at);
        app.focus = Pane::Composer;
        assert_eq!(paths(&app), std::slice::from_ref(&photo));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        let again = app.attach.last_send();
        let beta = at(&app, "!b").unwrap();
        app.open_room(beta);
        app.on_tick();
        assert!(at(&app, "!a").is_some());
        app.on_matrix(MatrixEvent::FilesSent(again));
        assert!(at(&app, "!a").is_none());
        assert!(app.is_left_out("!a"));
    }

    #[test]
    fn each_answer_gives_back_the_files_of_its_own_send() {
        let scratch = Scratch::new("app-two-sends");
        let first = scratch.file("first.txt", b"hello");
        let second = scratch.file("second.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(first.display().to_string()));
        app.on_event(key(KeyCode::Enter));
        let first_send = app.attach.last_send();
        app.open_room(1);
        app.focus = Pane::Composer;
        app.on_event(InputEvent::Paste(second.display().to_string()));
        app.on_event(key(KeyCode::Enter));
        let second_send = app.attach.last_send();
        assert_ne!(first_send, second_send);
        assert_eq!(sent(&mut commands).len(), 2);

        // The second is done, then the first fails: the first's file comes back, to
        // the room it was sent in, and the second's does not.
        app.on_matrix(MatrixEvent::FilesSent(second_send));
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: first_send,
            reason: "no".to_owned(),
        });
        assert!(app.attachments().is_empty());
        app.open_room(0);
        assert_eq!(paths(&app), std::slice::from_ref(&first));

        // An answer for a send that is not out (answered twice) changes nothing.
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: second_send,
            reason: "late".to_owned(),
        });
        assert_eq!(paths(&app), std::slice::from_ref(&first));
        app.open_room(1);
        assert!(app.attachments().is_empty());
    }

    /// Pastes `names`, each made in `scratch`, and sends them with `caption`. The number of
    /// the send.
    fn send_files(app: &mut App, scratch: &Scratch, names: &[&str], caption: &str) -> u64 {
        let pasted: Vec<String> = names
            .iter()
            .map(|name| scratch.file(name, b"hello").display().to_string())
            .collect();
        app.on_event(InputEvent::Paste(pasted.join("\n")));
        type_text(app, caption);
        app.on_event(key(KeyCode::Enter));
        app.attach.last_send()
    }

    /// The worker's word on the file at `at` of `send`: refused, or in the send queue.
    pub(in crate::app) fn told_of(app: &mut App, send: u64, at: usize, refused: Option<&str>) {
        app.on_matrix(MatrixEvent::FileOfSend {
            send,
            at,
            result: match refused {
                None => Ok(number(send, at)),
                Some(reason) => Err(reason.to_owned()),
            },
        });
    }

    /// What the file at `at` of `send` is in the timeline once it is in the send queue.
    fn number(send: u64, at: usize) -> ItemRef {
        ItemRef::Transaction(format!("{send}-{at}"))
    }

    /// The conversation has the messages it had, and `ours`: each with its number and its text.
    fn now_has(app: &mut App, ours: &[(ItemRef, &str)]) {
        let ours = ours.iter().map(|(item, body)| Message {
            id: format!("{body} is here"),
            item: Some(item.clone()),
            body: (*body).to_owned(),
            own: true,
            state: crate::model::SendState::Sending,
            ..Message::default()
        });
        let mut messages = vec![remote("one", "first"), remote("two", "second")];
        messages.extend(ours);
        app.on_matrix(MatrixEvent::Timeline {
            room_id: app.room_id().unwrap(),
            generation: app.generation,
            messages,
            reached_start: true,
            detached: None,
        });
    }

    /// Time passes, and the app has its beat.
    fn passes(app: &mut App, clock: &GivenClock, millis: u64) {
        clock.pass(std::time::Duration::from_millis(millis));
        app.on_tick();
    }

    /// The texts of the messages behind the first two.
    fn behind(app: &App) -> Vec<&str> {
        let messages = app.messages().iter().skip(2);
        messages.map(|message| message.body.as_str()).collect()
    }

    fn names(app: &App) -> Vec<&str> {
        let files = app.attachments().iter();
        files.map(|file| file.name.as_str()).collect()
    }

    /// The texts sent so far, each with its room; anything else sent is forgotten.
    fn texts(commands: &mut UnboundedReceiver<MatrixCmd>) -> Vec<(String, String)> {
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::Send {
                    room_id,
                    message: Outgoing::Text { plain, .. },
                    ..
                } => Some((room_id, plain)),
                _ => None,
            })
            .collect()
    }

    /// The stand-ins of the open conversation: what each says of its file, and its label.
    fn stand_ins(app: &App) -> Vec<(String, String)> {
        app.messages()
            .iter()
            .filter(|message| message.local.is_some())
            .map(|message| (message.body.clone(), message.sending_label()))
            .collect()
    }

    /// A file of several that is refused comes back into the composer, with the reason, and
    /// what was begun there is as it was. Enter in that moment sends what was written alone,
    /// not as the file's caption.
    #[test]
    fn a_refused_file_of_several_comes_back_beside_what_was_begun() {
        let scratch = Scratch::new("app-refused-one");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "caption");
        assert_eq!(sent(&mut commands).len(), 1);
        type_text(&mut app, "something new");
        told_of(&mut app, send, 0, None);
        assert!(names(&app).is_empty());
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        assert_eq!(names(&app), ["2.txt"]);
        assert_eq!(
            toast(&app),
            "2.txt does not exist. It is back in the composer"
        );
        assert_eq!(app.composer.text(), "something new");
        type_text(&mut app, "!");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(
            texts(&mut commands),
            [("!a".to_owned(), "something new!".to_owned())]
        );
        assert_eq!(names(&app), ["2.txt"]);
        assert!(app.composer.is_empty());
        // The rest went, and the file still waits.
        told_of(&mut app, send, 2, None);
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(names(&app), ["2.txt"]);
        // Once the user has seen it, it goes as any other does.
        app.after_a_pause();
        type_text(&mut app, "again");
        app.on_event(key(KeyCode::Enter));
        let again = sent(&mut commands);
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].1, [scratch.0.join("2.txt")]);
        assert!(again[0].2.is_some());
        assert!(names(&app).is_empty());
    }

    /// More than one refused: all of them are back, in their order, and one line names the
    /// first and counts them. On a phone it says so with the reason, however long the name.
    #[test]
    fn several_refused_files_come_back_with_one_line_for_all() {
        let scratch = Scratch::new("app-refused-more");
        let (mut app, mut commands) = connected();
        let send = send_files(
            &mut app,
            &scratch,
            &["1.txt", "2.txt", "3.txt", "4.txt"],
            "",
        );
        assert_eq!(sent(&mut commands).len(), 1);
        let long = format!("{}.mp4", "holiday-at-the-sea-".repeat(8));
        let reason = upload::too_large(&long, 250_000_000, Some(100_000_000)).unwrap();
        told_of(&mut app, send, 0, None);
        told_of(&mut app, send, 1, Some(&reason));
        // What the last two lines say, where a toast is.
        let said = |app: &mut App, width, height| {
            let shown = screen(app, width, height).replace('"', " ");
            let lines: Vec<&str> = shown.lines().collect();
            let last = lines[lines.len() - 2..].join(" ");
            last.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let phone = said(&mut app, 41, 20);
        assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
        assert!(phone.contains("is too large: 250 MB"), "{phone}");
        told_of(&mut app, send, 2, None);
        told_of(&mut app, send, 3, Some("4.txt does not exist"));
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(names(&app), ["2.txt", "4.txt"]);
        assert_eq!(toast(&app), format!("2 files came back. {reason}"));
        let phone = said(&mut app, 41, 20);
        assert!(phone.contains("2 files came back"), "{phone}");
        assert!(phone.contains("holiday-at-the-sea-"), "{phone}");
        assert!(phone.contains("is too large: 250 MB"), "{phone}");
        let terminal = said(&mut app, 80, 24);
        assert!(terminal.ends_with(&reason), "{terminal}");
    }

    /// New files with a caption of their own are being got ready as a refused one comes back:
    /// it stands behind them, and Enter waits until the user has seen it.
    #[test]
    fn a_refused_file_stands_behind_the_files_attached_since() {
        let scratch = Scratch::new("app-refused-behind");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        let new = scratch.file("new.txt", b"new");
        app.on_event(InputEvent::Paste(new.display().to_string()));
        type_text(&mut app, "of the new one");
        assert_eq!(sent(&mut commands).len(), 1);
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        assert_eq!(names(&app), ["new.txt", "2.txt"]);
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert_eq!(toast(&app), "Press Enter again to send the files");
        // Another key sends.
        let composer = crate::keymap::Context::Composer;
        app.keymap
            .apply_rebind(composer, Action::Send, KeyCode::F(5), KeyModifiers::NONE);
        app.on_event(key(KeyCode::F(5)));
        assert!(sent(&mut commands).is_empty());
        assert_eq!(toast(&app), "Press F5 again to send the files");
        app.keymap.unbind_action(composer, Action::Send).unwrap();
        app.perform(Action::Send);
        assert!(sent(&mut commands).is_empty());
        assert_eq!(toast(&app), "Once more to send the files");
        app.keymap
            .apply_rebind(composer, Action::Send, KeyCode::Enter, KeyModifiers::NONE);
        app.set_key_bar(true);
        app.on_event(key(KeyCode::Enter));
        assert!(sent(&mut commands).is_empty());
        assert_eq!(toast(&app), "Tap ➤ again to send the files");
        app.set_key_bar(false);
        assert_eq!(names(&app), ["new.txt", "2.txt"]);
        assert_eq!(app.composer.text(), "of the new one");
        app.after_a_pause();
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
    }

    /// Ctrl-C in the moment a file comes back clears what the user has attached and written,
    /// not the file, which they have not seen yet. The next one takes it, too.
    #[test]
    fn clearing_the_draft_leaves_a_file_that_has_just_come_back() {
        let scratch = Scratch::new("app-refused-clear");
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        let new = scratch.file("new.txt", b"new");
        app.on_event(InputEvent::Paste(new.display().to_string()));
        type_text(&mut app, "of the new one");
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        assert_eq!(names(&app), ["new.txt", "2.txt"]);
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(names(&app), ["2.txt"]);
        assert!(app.composer.is_empty());
        app.after_a_pause();
        app.on_event(InputEvent::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));
        assert!(names(&app).is_empty());
    }

    /// Backspace held down to delete a text goes on when that is gone, and takes off files
    /// from the last one: not one that came back meanwhile.
    #[test]
    fn a_held_backspace_does_not_take_off_a_file_that_has_just_come_back() {
        let scratch = Scratch::new("app-refused-backspace");
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        let new = scratch.file("new.txt", b"new");
        app.on_event(InputEvent::Paste(new.display().to_string()));
        type_text(&mut app, "ab");
        app.on_event(key(KeyCode::Backspace));
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        app.on_event(key(KeyCode::Backspace));
        assert!(app.composer.is_empty());
        assert_eq!(names(&app), ["new.txt", "2.txt"]);
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(names(&app), ["2.txt"]);
        app.on_event(key(KeyCode::Backspace));
        assert_eq!(names(&app), ["2.txt"]);
        app.after_a_pause();
        app.on_event(key(KeyCode::Backspace));
        assert!(names(&app).is_empty());
    }

    /// The user went on in another room: the file is back where it was sent from, and what
    /// is open stays as it is.
    #[test]
    fn a_refused_file_comes_back_where_it_was_sent_from() {
        let scratch = Scratch::new("app-refused-elsewhere");
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        app.open_room(1);
        type_text(&mut app, "to Beta");
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert!(names(&app).is_empty());
        assert_eq!(app.composer.text(), "to Beta");
        assert_eq!(
            toast(&app),
            "2.txt does not exist. It is back in its conversation"
        );
        app.open_room(0);
        assert_eq!(names(&app), ["2.txt"]);
        // Its room is gone by the time the next is refused: told, and nothing else.
        let send = send_files(&mut app, &scratch, &["3.txt", "4.txt"], "");
        app.rooms.remove(0);
        app.active = 0;
        told_of(&mut app, send, 1, Some("4.txt does not exist"));
        assert_eq!(toast(&app), "4.txt does not exist. It was not sent");
        assert!(names(&app).is_empty());
    }

    /// The connection crashes after a file was refused: only what the worker had not told of
    /// comes back with the restart, and what the user took off stays away.
    #[test]
    fn a_restart_gives_back_only_the_files_not_told_of() {
        let scratch = Scratch::new("app-refused-restart");
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt", "3.txt"], "");
        told_of(&mut app, send, 0, None);
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        app.remove_attachment(0);
        assert!(app.return_handed_files_on_restart());
        assert_eq!(names(&app), ["3.txt"]);
    }

    /// An app that a worker's crash is a crash for, as [`connected`] otherwise.
    fn signed_in() -> (App, UnboundedReceiver<MatrixCmd>) {
        let (mut app, commands) = connected();
        app.is_demo = false;
        app.user_id = Some("@me:example.org".into());
        (app, commands)
    }

    /// The next worker, after a crash: it is logged in. What the app asks of it.
    fn next_worker(app: &mut App) -> UnboundedReceiver<MatrixCmd> {
        let (handle, commands) = MatrixHandle::for_test();
        app.attach_worker(handle);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        commands
    }

    /// The rooms of [`connected`], as a worker lists them.
    fn listed() -> MatrixEvent {
        let room = |id: &str, name: &str| crate::matrix::RoomSummary {
            id: id.to_owned(),
            name: name.to_owned(),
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
            encrypted: false,
            call_participants: 0,
            lineage: crate::replaced::Lineage::default(),
        };
        MatrixEvent::Rooms(vec![room("!a", "Alpha"), room("!b", "Beta")])
    }

    /// A file in Alpha that was noted as waiting, as the next start finds it.
    fn cut(name: &str) -> crate::matrix::Interrupted {
        crate::matrix::Interrupted {
            room_id: "!a".into(),
            name: name.into(),
            size: 5,
            waiting: true,
            maybe_sent: false,
        }
    }

    /// The caption is in the send queue with the first file: no draft any more, while the
    /// others are being read. The store does not keep it, and a crash does not bring it back.
    #[test]
    fn a_caption_that_went_with_the_first_file_does_not_come_back() {
        let scratch = Scratch::new("app-caption-went");
        let (mut app, mut commands) = signed_in();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "the caption");
        let stored = |commands: &mut UnboundedReceiver<MatrixCmd>| -> Vec<String> {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter_map(|command| match command {
                    MatrixCmd::SaveDraft { text, .. } => Some(text),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(stored(&mut commands), ["the caption"]);
        type_text(&mut app, "something new");
        let _ = stored(&mut commands);
        told_of(&mut app, send, 0, None);
        assert_eq!(stored(&mut commands), ["something new"]);
        app.on_worker_crashed(true);
        assert_eq!(names(&app), ["2.txt"]);
        assert_eq!(app.composer.text(), "something new");
        let mut commands = next_worker(&mut app);
        app.on_matrix(listed());
        let kept = stored(&mut commands);
        assert!(
            !kept.iter().any(|text| text.contains("the caption")),
            "{kept:?}"
        );
    }

    /// What a restart gave back is known until the start after it, which had nothing to tell.
    /// A file that is lost later is told of, though it is the same one by its room, name and
    /// size.
    #[test]
    fn what_a_restart_gave_back_hides_no_later_loss() {
        let scratch = Scratch::new("app-given-back-once");
        let (mut app, _commands) = signed_in();
        for n in 1..=5 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        app.on_worker_crashed(true);
        assert_eq!(names(&app).len(), 5);
        // Its notes had not reached the store: there is nothing to tell of.
        let _commands = next_worker(&mut app);
        app.on_matrix(listed());
        app.on_matrix(MatrixEvent::SessionRestarting);
        app.on_matrix(MatrixEvent::LoggedIn {
            user_id: "@me:example.org".into(),
        });
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut("5.txt")],
            more: 1,
        });
        let told = toast(&app);
        assert!(told.starts_with("2 files were not sent"), "{told}");
        assert!(told.contains("5.txt (5 B)"), "{told}");
    }

    /// The worker keeps the notes of so many files, and counts the others: one that is back in
    /// the composer and is not among those noted is one of the others.
    #[test]
    fn a_file_that_is_back_and_was_only_counted_is_counted_no_more() {
        let scratch = Scratch::new("app-given-back-counted");
        let (mut app, _commands) = signed_in();
        for n in 1..=5 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        app.on_worker_crashed(true);
        let _commands = next_worker(&mut app);
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut("other.txt")],
            more: 3,
        });
        let told = toast(&app);
        assert!(told.starts_with("3 files were not sent"), "{told}");
    }

    /// The rescue gives everything back at once. Of what was being written at that moment nobody
    /// knows whether it went, and the user hears it then, too, once.
    #[test]
    fn what_may_have_gone_as_the_worker_crashed_is_not_called_unsent() {
        let scratch = Scratch::new("app-crash-unsure");
        let words = "It is not known whether your last message was sent";
        for (with_file, restarts) in [(true, true), (true, false), (false, true), (false, false)] {
            let (mut app, mut commands) = signed_in();
            let unsure = if with_file {
                let send = send_files(&mut app, &scratch, &["1.txt"], "the caption");
                MatrixEvent::FilesUnsure { send, from: 0 }
            } else {
                type_text(&mut app, "the caption");
                app.on_event(key(KeyCode::Enter));
                let mut asked = std::iter::from_fn(|| commands.try_recv().ok());
                let send = asked.find_map(|command| match command {
                    MatrixCmd::Send { send, .. } => Some(send),
                    _ => None,
                });
                MatrixEvent::TextUnsure(send.unwrap())
            };
            app.on_matrix(MatrixEvent::WorkerCrashing);
            app.on_matrix(unsure);
            app.on_worker_crashed(restarts);
            assert!(toast(&app).contains(words), "{}", toast(&app));
            assert_eq!(app.composer.text(), "the caption");
            assert_eq!(names(&app).len(), usize::from(with_file));
            app.on_worker_crashed(restarts);
            let said = app.toast.as_ref().map(|(said, _)| said.clone());
            assert!(!said.unwrap_or_default().contains(words));
        }
    }

    /// The worker crashes in the moment in which a file that had waited went, and its note is
    /// being taken from the store. The file went: it is not back, and the next start, which
    /// may find the note, does not tell of it as lost.
    #[test]
    fn a_file_that_went_as_the_worker_crashed_is_not_told_as_lost() {
        let scratch = Scratch::new("app-went-in-crash");
        for last in [false, true] {
            let (mut app, _commands) = signed_in();
            let first = send_files(&mut app, &scratch, &["1.txt"], "");
            for n in 2..=4 {
                send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
            }
            let files = ["5a.txt", "5b.txt", "5c.txt"];
            let fifth = send_files(&mut app, &scratch, &files, "the fifth");
            app.on_matrix(MatrixEvent::FilesSent(first));
            told_of(&mut app, fifth, 0, None);
            // What the send owed as it was stopped.
            app.on_matrix(MatrixEvent::WorkerCrashing);
            if last {
                told_of(&mut app, fifth, 1, None);
                app.on_matrix(MatrixEvent::FilesSent(fifth));
            } else {
                app.on_matrix(MatrixEvent::FilesPartlySent {
                    send: fifth,
                    from: 2,
                    reason: "stopped".to_owned(),
                });
            }
            app.on_worker_crashed(true);
            let (back, found) = if last {
                (vec!["2.txt", "3.txt", "4.txt"], vec![cut("5c.txt")])
            } else {
                let back = vec!["2.txt", "3.txt", "4.txt", "5c.txt"];
                (back, vec![cut("5b.txt"), cut("5c.txt")])
            };
            assert_eq!(names(&app), back);
            assert_eq!(app.composer.text(), "");
            let _commands = next_worker(&mut app);
            app.toast = None;
            app.on_matrix(MatrixEvent::BigUploadsInterrupted {
                uploads: found,
                more: 0,
            });
            assert_eq!(toast(&app), "");
        }
    }

    /// The user has just taken out a file as the worker crashes. It does not come back with the
    /// others, and the next session, which may find it noted all the same, does not tell of it as
    /// lost.
    #[test]
    fn a_file_that_is_out_as_the_worker_crashes_is_not_told_as_lost() {
        let scratch = Scratch::new("app-out-in-crash");
        let (mut app, _commands) = signed_in();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        let send = send_files(&mut app, &scratch, &["5a.txt", "5b.txt"], "the fifth");
        app.on_matrix(MatrixEvent::WorkerCrashing);
        let taken = true;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at: 1, taken });
        app.on_worker_crashed(true);
        assert_eq!(names(&app), ["1.txt", "2.txt", "3.txt", "4.txt", "5a.txt"]);
        assert_eq!(app.composer.text(), "the fifth");
        let _commands = next_worker(&mut app);
        app.toast = None;
        app.on_matrix(MatrixEvent::BigUploadsInterrupted {
            uploads: vec![cut("5a.txt"), cut("5b.txt")],
            more: 0,
        });
        assert_eq!(toast(&app), "");
    }

    /// A word on a file that the send does not have changes nothing: it is not counted among
    /// those refused.
    #[test]
    fn a_word_on_a_file_that_a_send_does_not_have_is_not_counted() {
        let scratch = Scratch::new("app-refused-no-file");
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        told_of(&mut app, send, 7, Some("7.txt does not exist"));
        assert!(names(&app).is_empty());
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        assert_eq!(names(&app), ["2.txt"]);
        assert_eq!(
            toast(&app),
            "2.txt does not exist. It is back in the composer"
        );
    }

    /// The worker gets a send at once also while it reads as many files as it can: what is
    /// written after it must not overtake it. The files of such a one are noted as on their way
    /// before the worker hears of the send.
    #[test]
    fn a_fifth_send_is_handed_over_at_once_and_noted() {
        let scratch = Scratch::new("app-fifth-send");
        let (mut app, mut commands) = connected();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
        }
        assert_eq!(sent(&mut commands).len(), 4);
        let fifth = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "both");
        type_text(&mut app, "after it");
        app.on_event(key(KeyCode::Enter));
        let order: Vec<&str> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Waiting { files, .. }) => {
                    assert_eq!(files.len(), 2);
                    Some("noted")
                }
                MatrixCmd::SendFiles {
                    send,
                    caption,
                    noted,
                    ..
                } => {
                    assert_eq!((send, noted.len()), (fifth, 2));
                    assert!(caption.is_some());
                    Some("files")
                }
                MatrixCmd::Send { .. } => Some("text"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["noted", "files", "text"]);
        assert!(app.composer.is_empty() && names(&app).is_empty());
        app.on_matrix(MatrixEvent::FilesSent(fifth));
        assert!(sent(&mut commands).is_empty());
    }

    /// A small picture is in the chat before anybody misses it. What takes longer than a second
    /// is shown, from the first send on: each file until the conversation has the message itself,
    /// so that it is there once at every moment. A refused one goes back to the composer.
    #[test]
    fn a_file_is_shown_as_on_its_way_once_that_takes_longer_than_a_second() {
        let scratch = Scratch::new("app-long-files");
        let clock = GivenClock::start();
        let (mut app, _commands) = connected();
        let files = ["one.txt", "two.txt", "three.txt"];
        let send = send_files(&mut app, &scratch, &files, "all of them");
        for millis in [0, 500, 400] {
            passes(&mut app, &clock, millis);
            assert!(behind(&app).is_empty());
        }
        assert!(!screen(&mut app, 80, 24).contains("◌ sending"));
        passes(&mut app, &clock, 200);
        let shown = [
            "📎 one.txt · 5 B\nall of them",
            "📎 two.txt · 5 B",
            "📎 three.txt · 5 B",
        ];
        assert_eq!(behind(&app), shown);
        assert!(
            stand_ins(&app)
                .iter()
                .all(|(_, label)| label == "◌ sending")
        );
        let on_screen = screen(&mut app, 80, 24);
        assert!(on_screen.contains("◌ sending"), "{on_screen}");
        // It stays there until the conversation has the message, and the selection goes on to that.
        app.timeline.selected = Some(2);
        told_of(&mut app, send, 0, None);
        assert_eq!(behind(&app), shown);
        now_has(&mut app, &[]);
        assert_eq!(behind(&app), shown);
        let one = (number(send, 0), "one.txt");
        now_has(&mut app, std::slice::from_ref(&one));
        assert_eq!(behind(&app), ["one.txt", shown[1], shown[2]]);
        assert_eq!(app.timeline.selected, Some(2));
        // The list may be first.
        now_has(&mut app, &[one.clone(), (number(send, 1), "two.txt")]);
        told_of(&mut app, send, 1, None);
        assert_eq!(behind(&app), ["one.txt", "two.txt", shown[2]]);
        told_of(&mut app, send, 2, Some("three.txt does not exist"));
        assert_eq!(behind(&app), ["one.txt", "two.txt"]);
        assert_eq!(names(&app), ["three.txt"]);
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(behind(&app), ["one.txt", "two.txt"]);
        assert!(!app.big_uploads.shows_deferred());
    }

    /// Nothing flickers: what is in the send queue within the second never has a stand-in, also
    /// while others of the same send are still read.
    #[test]
    fn a_file_that_goes_within_a_second_has_no_stand_in() {
        let scratch = Scratch::new("app-quick-files");
        let clock = GivenClock::start();
        let (mut app, _commands) = connected();
        let quick = send_files(&mut app, &scratch, &["quick.txt"], "");
        let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
        passes(&mut app, &clock, 900);
        told_of(&mut app, quick, 0, None);
        app.on_matrix(MatrixEvent::FilesSent(quick));
        told_of(&mut app, send, 0, None);
        passes(&mut app, &clock, 200);
        assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
        // Nobody would hear of what is in a send any more.
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert!(behind(&app).is_empty());
    }

    /// The whole send is answered right behind its last file, before the conversation has the
    /// message: the stand-in waits for that all the same, but not for ever.
    #[test]
    fn the_last_stand_in_of_a_send_stays_until_the_message_is_there() {
        let scratch = Scratch::new("app-last-stand-in");
        let clock = GivenClock::start();
        let (mut app, _commands) = connected();
        for comes in [true, false] {
            let send = send_files(&mut app, &scratch, &["one.txt"], "");
            passes(&mut app, &clock, 1_100);
            told_of(&mut app, send, 0, None);
            app.on_matrix(MatrixEvent::FilesSent(send));
            passes(&mut app, &clock, 250);
            assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
            if comes {
                now_has(&mut app, &[(number(send, 0), "one.txt")]);
                assert_eq!(behind(&app), ["one.txt"]);
                now_has(&mut app, &[]);
            } else {
                passes(&mut app, &clock, 2_000);
            }
            assert!(behind(&app).is_empty());
        }
    }

    /// The server has the message before the conversation shows it, and that shows it by what the
    /// server calls it. The app hears of that before the message is there or after it, and before
    /// the message is said to be in the send queue or after it. No other message takes the place of
    /// a stand-in: neither older ones of ours that are loaded meanwhile, nor what we write after it.
    #[test]
    fn a_message_that_is_sent_already_takes_its_stand_ins_place() {
        let scratch = Scratch::new("app-sent-already");
        let clock = GivenClock::start();
        let (mut app, _commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
        passes(&mut app, &clock, 1_100);
        told_of(&mut app, send, 0, None);
        told_of(&mut app, send, 1, None);
        let shown = ["📎 one.txt · 5 B", "📎 two.txt · 5 B"];
        let ours = |n: u64, body: &str| Message {
            own: true,
            ..remote(&format!("ours {n}"), body)
        };
        let list = |app: &mut App, older: &[Message], newer: &[Message]| {
            let mut messages = older.to_vec();
            messages.extend([remote("one", "first"), remote("two", "second")]);
            messages.extend_from_slice(newer);
            app.on_matrix(MatrixEvent::Timeline {
                room_id: app.room_id().unwrap(),
                generation: app.generation,
                messages,
                reached_start: true,
                detached: None,
            });
        };
        let older = [ours(1, "one.txt"), ours(2, "two.txt")];
        list(&mut app, &older, &[]);
        let text = ours(3, "a text");
        list(&mut app, &older, std::slice::from_ref(&text));
        let all = ["one.txt", "two.txt", "first", "second", "a text"];
        let bodies = |app: &App| -> Vec<String> {
            let messages = app.messages().iter();
            messages.map(|message| message.body.clone()).collect()
        };
        assert_eq!(bodies(&app), [&all[..], &shown[..]].concat());
        // The second is there, and then the app hears that it is that one.
        let its_number = |at: usize| format!("{send}-{at}");
        let went = |app: &mut App, number: String, event_id: &str| {
            let event_id = event_id.to_owned();
            app.on_matrix(MatrixEvent::MessageWent { number, event_id });
        };
        let newer = [text, ours(4, "two.txt")];
        list(&mut app, &older, &newer);
        assert_eq!(bodies(&app).len(), 8);
        let found = (its_number(1), "$ours 4".to_owned());
        app.on_matrix(MatrixEvent::MessagesFound(vec![found]));
        let there = [&all[..], &["two.txt", shown[0]]].concat();
        assert_eq!(bodies(&app), there);
        // The first went, and is there a moment later.
        went(&mut app, its_number(0), "$ours 5");
        assert_eq!(bodies(&app), there);
        let newer = [&newer[..], &[ours(5, "one.txt")]].concat();
        list(&mut app, &older, &newer);
        let there = [&all[..], &["two.txt", "one.txt"]].concat();
        assert_eq!(bodies(&app), there);
        // This one went before the app heard that it was in the send queue.
        let send = send_files(&mut app, &scratch, &["one.txt"], "");
        app.a_second_passes();
        let newer = [&newer[..], &[ours(6, "one.txt")]].concat();
        went(&mut app, format!("{send}-0"), "$ours 6");
        list(&mut app, &older, &newer);
        assert_eq!(bodies(&app).len(), 9);
        told_of(&mut app, send, 0, None);
        assert_eq!(bodies(&app), [&there[..], &["one.txt"]].concat());
    }

    /// What is written after a file is in the conversation after it, as it goes out.
    #[test]
    fn a_text_written_after_a_file_stands_below_it() {
        let scratch = Scratch::new("app-text-below");
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt"], "");
        type_text(&mut app, "after it");
        app.on_event(key(KeyCode::Enter));
        let order: Vec<&str> = std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::SendFiles { .. } => Some("file"),
                MatrixCmd::Send { .. } => Some("text"),
                _ => None,
            })
            .collect();
        assert_eq!(order, ["file", "text"]);
        passes(&mut app, &clock, 1_100);
        assert_eq!(behind(&app), ["📎 one.txt · 5 B"]);
        told_of(&mut app, send, 0, None);
        let text = (ItemRef::Transaction("text".to_owned()), "after it");
        now_has(&mut app, &[(number(send, 0), "one.txt"), text]);
        assert_eq!(behind(&app), ["one.txt", "after it"]);
    }

    /// The second goes on while another conversation is open, and what is on its way is shown
    /// only where it goes.
    #[test]
    fn a_file_on_its_way_is_shown_in_its_own_conversation() {
        let scratch = Scratch::new("app-other-room");
        let clock = GivenClock::start();
        let (mut app, mut commands) = connected();
        let of_room = send_files(&mut app, &scratch, &["room.txt"], "");
        app.open_thread(0);
        let of_thread = send_files(&mut app, &scratch, &["thread.txt"], "");
        assert_eq!(sent(&mut commands).len(), 2);
        app.close_thread();
        app.open_room(1);
        passes(&mut app, &clock, 1_100);
        assert!(stand_ins(&app).is_empty());
        app.open_room(0);
        let shown = |app: &App| -> Vec<String> {
            stand_ins(app).into_iter().map(|(body, _)| body).collect()
        };
        assert_eq!(shown(&app), ["📎 room.txt · 5 B"]);
        app.open_thread(0);
        assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
        // Each goes where it is open or not.
        told_of(&mut app, of_room, 0, Some("room.txt does not exist"));
        assert_eq!(shown(&app), ["📎 thread.txt · 5 B"]);
        told_of(&mut app, of_thread, 0, Some("thread.txt does not exist"));
        assert!(shown(&app).is_empty());
        app.close_thread();
        assert!(shown(&app).is_empty());
    }

    /// A file can be taken back from the first send on, until the worker writes it into the send
    /// queue.
    #[test]
    fn a_file_of_the_first_send_is_taken_back() {
        let scratch = Scratch::new("app-first-taken-back");
        for taken in [true, false] {
            let clock = GivenClock::start();
            let (mut app, mut commands) = connected();
            let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
            passes(&mut app, &clock, 1_100);
            assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
            app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
            let (said, caption) = if taken {
                let said = "one.txt: upload cancelled, nothing was sent: \
                            the text is back in the composer";
                (said, "a caption")
            } else {
                (TOO_LATE_TO_TAKE_OUT, "")
            };
            assert_eq!(toast(&app), said);
            assert_eq!(app.composer.text(), caption);
            assert_eq!(behind(&app).len(), usize::from(!taken));
            assert_eq!(app.attach.handed.contains_key(&send), !taken);
        }
    }

    /// The user presses Del on the only file of a message as the worker has just written it into
    /// the send queue. The word on that, and the one that all is sent, come first. The user hears
    /// all the same that it goes, on a phone, too.
    #[test]
    fn a_file_that_went_as_it_was_taken_back_is_told_of() {
        let scratch = Scratch::new("app-just-went");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
        app.a_second_passes();
        assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
        told_of(&mut app, send, 0, None);
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
        let shown = screen(&mut app, 41, 20).replace('"', " ");
        let lines: Vec<&str> = shown.lines().collect();
        let last = lines[lines.len() - 2..].join(" ");
        let last = last.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(last.contains(TOO_LATE_TO_TAKE_OUT), "{last}");
        // It is told once, though the worker answers Del as well: not after the next Del, which
        // cancels the message.
        app.toast = None;
        assert_eq!(deletes(&mut app, &mut commands, 0), []);
        assert!(behind(&app).is_empty());
        let taken = false;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
        assert!(app.toast.is_none());
    }

    /// The connection is just made anew: what the worker is asked to do would be lost. So nothing
    /// goes from the chat as if it were cancelled, and the user hears why.
    #[test]
    fn no_file_is_cancelled_while_the_worker_is_away() {
        let scratch = Scratch::new("app-cancel-away");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt", "two.txt"], "");
        app.a_second_passes();
        told_of(&mut app, send, 0, None);
        let shown: Vec<String> = behind(&app).into_iter().map(str::to_owned).collect();
        app.session_restarting = true;
        for at in 0..2 {
            app.toast = None;
            while commands.try_recv().is_ok() {}
            assert_eq!(deletes(&mut app, &mut commands, at), []);
            let said = "Not connected; cannot cancel the upload right now";
            assert_eq!(toast(&app), said);
            assert_eq!(behind(&app), shown);
        }
        app.session_restarting = false;
        assert_eq!(deletes(&mut app, &mut commands, 1), [(send, 1)]);
    }

    /// Del is pressed on a file, and the room is gone from the list and there again before the
    /// worker answers: that is no news of a file that anybody sees.
    #[test]
    fn nothing_is_said_of_a_file_whose_room_went_meanwhile() {
        let scratch = Scratch::new("app-room-went");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["one.txt"], "");
        app.a_second_passes();
        assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 0)]);
        app.forget_big_uploads("!a");
        app.toast = None;
        let taken = false;
        app.on_matrix(MatrixEvent::FileTakenOut { send, at: 0, taken });
        assert!(app.toast.is_none());
    }

    /// In the send queue it is a message on its way, though the chat has not got that yet: Del
    /// cancels it as one, and the caption, which went with it, is not shown with the next.
    #[test]
    fn a_file_that_just_went_is_cancelled_as_a_message() {
        let scratch = Scratch::new("app-went-cancelled");
        let (mut app, mut commands) = connected();
        let files = ["one.txt", "two.txt"];
        let send = send_files(&mut app, &scratch, &files, "both");
        app.a_second_passes();
        told_of(&mut app, send, 0, None);
        assert_eq!(behind(&app), ["📎 one.txt · 5 B\nboth", "📎 two.txt · 5 B"]);
        while commands.try_recv().is_ok() {}
        app.timeline.selected = Some(app.messages().len() - 2);
        app.perform(Action::Focus(Pane::Timeline));
        app.perform(Action::Delete);
        let asked: Vec<MatrixCmd> = std::iter::from_fn(|| commands.try_recv().ok()).collect();
        let is_it = |command: &MatrixCmd| {
            matches!(command, MatrixCmd::Redact { room_id, item, .. }
                if room_id == "!a" && *item == number(send, 0))
        };
        assert!(asked.iter().any(is_it));
        let asks_the_worker =
            |command: &MatrixCmd| matches!(command, MatrixCmd::TakeFileOut { .. });
        assert!(!asked.iter().any(asks_the_worker));
        assert_eq!(behind(&app), ["📎 two.txt · 5 B"]);
        assert!(app.composer.is_empty() && app.toast.is_none());
        // The other goes on.
        assert_eq!(deletes(&mut app, &mut commands, 0), [(send, 1)]);
    }

    /// The user presses Del, and the file comes back into the composer by itself in the same
    /// moment: that is what the user hears, and no more.
    #[test]
    fn a_file_that_comes_back_as_it_is_taken_out_is_told_of_once() {
        let scratch = Scratch::new("app-back-as-taken");
        for whole in [true, false] {
            let (mut app, mut commands) = connected();
            let files = ["one.txt", "two.txt"];
            let send = send_files(&mut app, &scratch, &files, "both");
            app.a_second_passes();
            let at = usize::from(!whole);
            assert_eq!(deletes(&mut app, &mut commands, at), [(send, at)]);
            let reason = "it does not exist";
            if whole {
                app.on_matrix(MatrixEvent::FilesNotSent {
                    send,
                    reason: reason.to_owned(),
                });
            } else {
                told_of(&mut app, send, 0, None);
                told_of(&mut app, send, 1, Some(reason));
            }
            let said = toast(&app).to_owned();
            assert!(said.contains(reason), "{said}");
            let taken = false;
            app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
            assert_eq!(toast(&app), said);
        }
    }

    /// Del on the stand-in at `at` of those shown: what the worker is asked to take out.
    fn deletes(
        app: &mut App,
        commands: &mut UnboundedReceiver<MatrixCmd>,
        at: usize,
    ) -> Vec<(u64, usize)> {
        let messages = app.messages().iter().enumerate();
        let mut stand_ins = messages.filter(|(_, message)| message.local.is_some());
        app.timeline.selected = Some(stand_ins.nth(at).unwrap().0);
        app.perform(Action::Focus(Pane::Timeline));
        app.perform(Action::Delete);
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                MatrixCmd::TakeFileOut { send, at } => Some((send, at)),
                _ => None,
            })
            .collect()
    }

    /// Whether a file that is with the worker is being written into the send queue, only the worker
    /// knows. The app asks it, and does what it says: a file that is out is gone, another stays.
    #[test]
    fn a_file_with_the_worker_is_taken_out_if_the_worker_says_so() {
        let scratch = Scratch::new("app-taken-out");
        let (mut app, mut commands) = connected();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
        }
        let files = ["one.txt", "two.txt", "three.txt"];
        let send = send_files(&mut app, &scratch, &files, "all\nof them");
        assert_eq!(sent(&mut commands).len(), 5);
        app.a_second_passes();
        let shown = |app: &App| -> Vec<String> {
            let shown = stand_ins(app).into_iter().map(|(body, _)| body);
            shown.filter(|body| !body.contains("clip-")).collect()
        };
        let all = shown(&app);
        assert_eq!(all.len(), 3);
        app.timeline.selected = Some(app.messages().len() - 1);
        app.perform(Action::Focus(Pane::Timeline));
        let facts = crate::menu::MessageFacts {
            connected: true,
            ..Default::default()
        };
        let last = app.messages().last().unwrap();
        let items = crate::menu::message_items(last, facts, &app.keymap);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "Cancel upload");
        let hints = screen(&mut app, 120, 24);
        assert!(hints.contains("cancel upload"), "{hints}");

        let taken_out = |app: &mut App, at, taken| {
            let send = app.attach.last_send();
            app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
        };
        // It is being written by now. (Before it are those of the first four.)
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
        assert_eq!(shown(&app), all, "the worker has not answered yet");
        taken_out(&mut app, 0, false);
        assert_eq!(shown(&app), all);
        assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
        // It was not, and the caption goes with the next.
        app.toast = None;
        for _ in 0..2 {
            assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
        }
        taken_out(&mut app, 0, true);
        let said = "one.txt: upload cancelled, nothing was sent";
        assert_eq!(toast(&app), said);
        taken_out(&mut app, 0, false);
        assert_eq!(toast(&app), said, "the second Del says nothing of its own");
        let left = ["📎 two.txt · 5 B\nall\nof them", "📎 three.txt · 5 B"];
        assert_eq!(shown(&app), left);
        assert!(app.composer.is_empty());
        // One that went by the time the worker hears of it.
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 1)]);
        told_of(&mut app, send, 1, None);
        assert_eq!(toast(&app), TOO_LATE_TO_TAKE_OUT);
        now_has(&mut app, &[(number(send, 1), "two.txt")]);
        app.toast = None;
        taken_out(&mut app, 1, false);
        assert!(app.toast.is_none());
        // The caption went with it.
        assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 2)]);
        taken_out(&mut app, 2, true);
        assert!(shown(&app).is_empty() && app.composer.is_empty());
        app.on_matrix(MatrixEvent::FilesSent(send));
        assert_eq!(toast(&app), "three.txt: upload cancelled, nothing was sent");
        assert!(names(&app).is_empty() && app.composer.is_empty());
        assert!(!app.attach.handed.contains_key(&send));

        // The session ended at the same moment as the last one was taken out: what the worker
        // says of the rest is of no file that is left.
        let send = send_files(&mut app, &scratch, &["four.txt", "five.txt"], "");
        told_of(&mut app, send, 0, None);
        taken_out(&mut app, 1, true);
        app.toast = None;
        app.on_matrix(MatrixEvent::FilesPartlySent {
            send,
            from: 1,
            reason: "The connection stopped".to_owned(),
        });
        assert!(app.toast.is_none());
        assert!(names(&app).is_empty());
    }

    /// The user leaves the room before the worker answers Del, or the session ends: nobody is told
    /// of the file any more, and nothing of it is kept.
    #[test]
    fn a_file_taken_out_is_not_told_of_once_its_room_is_gone() {
        let scratch = Scratch::new("app-taken-out-gone");
        for (ended, taken) in [(false, false), (false, true), (true, false), (true, true)] {
            let (mut app, mut commands) = connected();
            for n in 1..=4 {
                send_files(&mut app, &scratch, &[&format!("clip-{n}.bin")], "");
            }
            let send = send_files(&mut app, &scratch, &["one.txt"], "a caption");
            app.a_second_passes();
            assert_eq!(deletes(&mut app, &mut commands, 4), [(send, 0)]);
            if ended {
                app.on_matrix(MatrixEvent::NeedLogin { reason: None });
            } else {
                app.rooms.retain(|room| room.id != "!a");
            }
            app.toast = None;
            let at = 0;
            app.on_matrix(MatrixEvent::FileTakenOut { send, at, taken });
            assert_eq!(toast(&app), "", "{ended} {taken}");
            let stays = !ended && !taken;
            assert_eq!(app.attach.handed.contains_key(&send), stays);
            let caption = super::super::drafts::Hand::Files(send);
            assert_eq!(app.drafts.is_out(caption), stays, "{ended} {taken}");
        }
    }

    /// The answer about a whole send takes its stand-ins away, also if the worker told of none
    /// of its files.
    #[test]
    fn a_send_that_comes_back_whole_leaves_no_stand_in() {
        let scratch = Scratch::new("app-fifth-back");
        let (mut app, _commands) = connected();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        let fifth = send_files(&mut app, &scratch, &["5.txt"], "the fifth");
        app.a_second_passes();
        assert_eq!(stand_ins(&app).len(), 5);
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: fifth,
            reason: "5.txt does not exist".to_owned(),
        });
        assert_eq!(stand_ins(&app).len(), 4);
        assert_eq!(names(&app), ["5.txt"]);
        assert_eq!(app.composer.text(), "the fifth");
    }

    /// Only so many sends may be out. One more is refused, and stays in the composer until one
    /// of them is through.
    #[test]
    fn a_send_too_many_stays_in_the_composer() {
        let scratch = Scratch::new("app-sends-full");
        let (mut app, mut commands) = connected();
        let first = send_files(&mut app, &scratch, &["first.txt"], "");
        for n in 1..MAX_SENDS_OUT {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        assert!(names(&app).is_empty());
        assert_eq!(sent(&mut commands).len(), MAX_SENDS_OUT);
        send_files(&mut app, &scratch, &["more.txt"], "and this");
        assert_eq!(names(&app), ["more.txt"]);
        assert_eq!(app.composer.text(), "and this");
        assert_eq!(toast(&app), TOO_MANY_SENDS);
        assert!(sent(&mut commands).is_empty());
        app.on_matrix(MatrixEvent::FilesSent(first));
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        assert!(names(&app).is_empty() && app.composer.is_empty());
    }

    /// The connection restarts while a send waits to be read: it is back in the composer with its
    /// caption, and the next session, which finds it noted, does not tell of it as lost. Of
    /// another file it does.
    #[test]
    fn a_waiting_send_is_back_after_a_restart_and_not_told_as_lost() {
        let scratch = Scratch::new("app-turn-restart");
        let (mut app, mut commands) = signed_in();
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        send_files(&mut app, &scratch, &["5.txt"], "the fifth");
        app.a_second_passes();
        assert_eq!(stand_ins(&app).len(), 5);
        app.on_worker_crashed(true);
        assert_eq!(names(&app).len(), 5);
        assert_eq!(app.composer.text(), "the fifth");
        assert!(stand_ins(&app).is_empty());
        let (handle, mut next) = MatrixHandle::for_test();
        app.matrix = Some(handle);
        while commands.try_recv().is_ok() {}
        app.toast = None;
        app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
        assert_eq!(toast(&app), "");
        let told = |commands: &mut UnboundedReceiver<MatrixCmd>| {
            std::iter::from_fn(|| commands.try_recv().ok()).any(|command| {
                matches!(
                    command,
                    MatrixCmd::BigUpload(crate::matrix::BigUploadCmd::Told)
                )
            })
        };
        assert!(told(&mut next));
        // Not twice: what a later start finds is another matter.
        app.on_big_uploads_interrupted(vec![cut("5.txt")], 0);
        assert!(toast(&app).contains("5.txt (5 B)"), "{}", toast(&app));
    }

    /// A room is left while a send to it is not read yet: it is shown no more, and those of
    /// other rooms are.
    #[test]
    fn a_send_that_is_not_read_yet_is_not_shown_once_its_room_is_gone() {
        let scratch = Scratch::new("app-fifth-room-gone");
        let (mut app, _commands) = connected();
        app.open_room(1);
        for n in 1..=4 {
            send_files(&mut app, &scratch, &[&format!("{n}.txt")], "");
        }
        app.open_room(0);
        send_files(&mut app, &scratch, &["alpha.txt"], "");
        app.a_second_passes();
        assert_eq!(stand_ins(&app).len(), 1);
        app.open_room(1);
        send_files(&mut app, &scratch, &["beta.txt"], "");
        app.a_second_passes();
        app.forget_big_uploads("!a");
        assert_eq!(stand_ins(&app).len(), 5);
        app.open_room(0);
        app.show_big_uploads();
        assert!(stand_ins(&app).is_empty());
    }

    /// Files that were refused, that wait, are being read or came back after a restart leave
    /// their number in the app's `Debug` output, not their names, their caption or the reason.
    #[test]
    fn the_debug_output_names_no_file_that_was_refused_or_waits() {
        let scratch = Scratch::new("app-turns-debug");
        let (mut app, _commands) = connected();
        let first = send_files(&mut app, &scratch, &["1.txt", "private-a.txt"], "");
        for _ in 2..=6 {
            send_files(&mut app, &scratch, &["private-b.txt"], "private words");
        }
        told_of(&mut app, first, 1, Some("private-a.txt does not exist"));
        let check = |app: &App| {
            // (The rooms' messages and the toast are what is on the screen.)
            for told in [
                format!("{:?}", app.attach),
                format!("{:?}", app.big_uploads),
            ] {
                assert!(!told.contains("private"), "{told}");
            }
        };
        assert!(app.attach.back.is_some());
        check(&app);
        app.on_matrix(MatrixEvent::FilesSent(first));
        assert!(format!("{:?}", app.big_uploads).contains("read_now: 5"));
        check(&app);
        app.return_handed_files_on_restart();
        assert!(format!("{:?}", app.big_uploads).contains("not_lost: 2"));
        check(&app);
    }

    /// Enter was pressed, and the files are being looked at on the disk, as a refused one of
    /// another send comes back: those go, and it stays.
    #[test]
    fn files_being_checked_go_without_one_that_comes_back() {
        let scratch = Scratch::new("app-refused-checked");
        let (mut app, mut commands) = connected();
        let send = send_files(&mut app, &scratch, &["1.txt", "2.txt"], "");
        assert_eq!(sent(&mut commands).len(), 1);
        app.set_async_fs_queries(true);
        let new = scratch.file("new.txt", b"new");
        app.attach_files(vec![upload::check(&new).unwrap()]);
        app.on_event(key(KeyCode::Enter));
        let id = app.fs_queries.pending_send.as_ref().expect("a check").id;
        told_of(&mut app, send, 1, Some("2.txt does not exist"));
        app.finish_send_attachments_check(id, vec![upload::check(&new)]);
        let gone = sent(&mut commands);
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].1, [new]);
        assert_eq!(names(&app), ["2.txt"]);
    }

    #[test]
    fn files_the_worker_has_taken_are_forgotten() {
        let scratch = Scratch::new("app-taken");
        let notes = scratch.file("notes.txt", b"hello");
        let (mut app, mut commands) = connected();
        app.on_event(InputEvent::Paste(notes.display().to_string()));
        type_text(&mut app, "the caption");
        app.on_event(key(KeyCode::Enter));
        assert_eq!(sent(&mut commands).len(), 1);
        app.on_matrix(MatrixEvent::FilesSent(app.attach.last_send()));
        // Every send is answered: nothing is kept to be given back.
        app.on_matrix(MatrixEvent::FilesNotSent {
            send: app.attach.last_send(),
            reason: "late".to_owned(),
        });
        assert!(app.attachments().is_empty());
        assert!(app.composer.is_empty());
    }

    #[test]
    fn browser_caps_pending_in_memory_bytes_while_allowing_picked_files() {
        use crate::files::PickedFile;
        use crate::platform::Platform;

        let (mut app, _commands) = connected();
        app.platform = Platform::Browser;

        let make_bytes = |name: &str, len: usize| Chosen {
            source: Source::Bytes {
                name: name.to_owned(),
                mime: "application/octet-stream".to_owned(),
                data: vec![1u8; len].into(),
                video: None,
                small: None,
            },
            name: name.to_owned(),
            size: len as u64,
        };

        // Two 16 MiB in-memory attachments hit the 32 MiB browser cap cleanly.
        assert_eq!(
            app.attach_files(vec![make_bytes("a.bin", 16 * 1024 * 1024)]),
            1
        );
        assert_eq!(app.pending_browser_bytes(), 16 * 1024 * 1024);
        assert_eq!(
            app.attach_files(vec![make_bytes("b.bin", 16 * 1024 * 1024)]),
            1
        );
        assert_eq!(app.pending_browser_bytes(), 32 * 1024 * 1024);

        // One more in-memory byte is refused even in another room.
        app.open_room(1);
        assert_eq!(app.attach_files(vec![make_bytes("c.bin", 1)]), 0);
        assert!(
            toast(&app).contains("Too many files waiting in memory"),
            "{}",
            toast(&app)
        );

        // Spilled-over `Source::Picked` files stay outside wasm memory and are still accepted.
        let picked = Chosen {
            source: Source::Picked(PickedFile::sized(
                "d.bin",
                "application/octet-stream",
                15_000_000,
            )),
            name: "d.bin".to_owned(),
            size: 15_000_000,
        };
        assert_eq!(app.attach_files(vec![picked]), 1);
        assert_eq!(app.pending_browser_bytes(), 32 * 1024 * 1024);
    }

    #[test]
    fn picking_same_file_twice_is_caught_even_after_spilling_to_picked() {
        use crate::files::PickedFile;

        let (mut app, _) = connected();
        app.set_platform(crate::platform::Platform::Browser);

        // First pick fits in memory as Source::Bytes (12 MB).
        let size = 12_000_000u64;
        let first = Chosen {
            source: Source::Bytes {
                name: "photo.jpg".to_owned(),
                mime: "image/jpeg".to_owned(),
                data: vec![0x42u8; size as usize].into(),
                video: None,
                small: None,
            },
            name: "photo.jpg".to_owned(),
            size,
        };
        assert_eq!(app.attach_files(vec![first]), 1);

        // Second pick of the exact same photo spills to Source::Picked -> still caught.
        let spilled_dup = Chosen {
            source: Source::Picked(
                PickedFile::sized("photo.jpg", "image/jpeg", size).with_last_modified(1_700_000),
            ),
            name: "photo.jpg".to_owned(),
            size,
        };
        assert_eq!(app.attach_files(vec![spilled_dup]), 0);
        assert!(toast(&app).contains("already attached"), "{}", toast(&app));

        // Two spilled picks with same name, size, and last_modified -> caught.
        let video_a = Chosen {
            source: Source::Picked(
                PickedFile::sized("clip.mp4", "video/mp4", 25_000_000)
                    .with_last_modified(1_700_001),
            ),
            name: "clip.mp4".to_owned(),
            size: 25_000_000,
        };
        let video_b = Chosen {
            source: Source::Picked(
                PickedFile::sized("clip.mp4", "video/mp4", 25_000_000)
                    .with_last_modified(1_700_001),
            ),
            name: "clip.mp4".to_owned(),
            size: 25_000_000,
        };
        let video_different_time = Chosen {
            source: Source::Picked(
                PickedFile::sized("clip.mp4", "video/mp4", 25_000_000)
                    .with_last_modified(1_700_999),
            ),
            name: "clip.mp4".to_owned(),
            size: 25_000_000,
        };
        assert_eq!(app.attach_files(vec![video_a]), 1);
        assert_eq!(app.attach_files(vec![video_b]), 0);
        assert_eq!(app.attach_files(vec![video_different_time]), 1);
    }
}
