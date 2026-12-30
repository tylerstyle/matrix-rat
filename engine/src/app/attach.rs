//! Attaching files to a message: dropped or pasted paths, the `/upload` command with
//! Tab completion (in the browser: its file picker, and the files it hands over,
//! `App::on_files`), and the files waiting in the composer until Enter sends them.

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
        self.files_partly_back(send, from, |unsent, count| {
            if unsent == 1 {
                format!("{reason}: 1 of {count} files was not sent. Attach it again")
            } else {
                format!("{reason}: {unsent} of {count} files were not sent. Attach them again")
            }
        });
    }

    /// The files of `send` from `from` on were not sent, those before were. `said` tells of so
    /// many out of all.
    pub(super) fn files_partly_back(
        &mut self,
        send: u64,
        from: usize,
        said: impl FnOnce(usize, usize) -> String,
    ) {
        // The worker crashes: the crash's rescue gives back the files that were not
        // sent, and keeps them on disk. The caption went with the first file.
        if self.worker_crashing
            && let Some(mut handed) = self.attach.handed.remove(&send)
        {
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
mod tests;
