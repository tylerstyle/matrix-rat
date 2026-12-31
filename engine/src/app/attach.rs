//! Attaching files to a message: dropped or pasted paths, the `/upload` command with
//! Tab completion (in the browser: its file picker, and the files it hands over,
//! `App::on_files`), and the files waiting in the composer until Enter sends them.
//!
//! In this file is what the app keeps of them, for each room and thread. How files join it is in
//! `adding.rs` and `upload_command.rs`, how they go out in `sending.rs`, and what became of them in
//! `answers.rs`. What would be lost as the browser's page or the app closes is in `leaving.rs`, and
//! what goes for good in `lost.rs`: with the app, because the files are ours, or with a session that
//! the server ends. Files on their way are shown by `app/big_upload.rs`.

mod adding;
mod answers;
mod leaving;
pub(super) mod lost;
mod sending;
mod upload_command;

use std::collections::HashMap;

use super::App;
use crate::clipboard::TempPicture;
use crate::upload::{Chosen, Source};

pub use leaving::ReloadLoses;

/// Defensive ceiling on cumulative in-memory (`Source::Bytes`) attachments waiting in the
/// composer or handed to the worker across all rooms on the browser. Files spilled to
/// `Source::Picked` live in browser `File` handles outside wasm memory and do not count
/// against this cap.
pub(crate) const BROWSER_MAX_PENDING_BYTES: u64 = 32 * 1024 * 1024;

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

    /// Drops what waits in a room and its threads: the room is gone. Temporary files and voice
    /// notes that still wait in other rooms' deferred sends stay (`uploads N3`).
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

    /// The files waiting to be sent to the open room.
    pub(crate) fn attachments(&self) -> &[Chosen] {
        self.attach.files(self.attach_scope().as_ref())
    }

    /// The conversation files are attached to right now: the open thread, else the room.
    pub(crate) fn attach_scope(&self) -> Option<Scope> {
        let room = self.room()?;
        Some((room.id.clone(), self.thread_key().map(str::to_owned)))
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
pub(super) mod tests;
