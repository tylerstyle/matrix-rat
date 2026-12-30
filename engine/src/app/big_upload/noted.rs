//! What the next start has to tell if the app ends now: the worker is told of the files that wait, and
//! of those that do no more. And the other way round, what an earlier session left unsent.

use super::behind::DeferredSend;
use super::{BigUploads, Phase};
use crate::app::App;
use crate::app::attach::Scope;
use crate::images::human_size;
use crate::matrix::{BigUploadCmd, Interrupted, MatrixCmd, WaitingFile};
use crate::upload::Chosen;

/// The worker notes a file waiting behind an upload under this number and up: the
/// uploads' own numbers count from 1, and stay far below.
pub(super) const WAITING_FILE: u64 = 1 << 62;

/// A file that waited, and that the worker may still have noted ([`WaitingFile`]) though it is
/// not lost: as it is noted.
pub(super) struct NotLost {
    pub(super) room_id: String,
    pub(super) name: String,
    pub(super) size: u64,
}

impl BigUploads {
    /// The files of `send` go to the worker: the numbers of their notes as waiting, in
    /// their order, which the worker forgets as each goes on (`MatrixCmd::SendFiles`'s
    /// `noted`). Until it answers they are kept on resume.
    pub(in crate::app) fn noted_until_answered(&mut self, send: &DeferredSend) -> Vec<u64> {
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

    /// `file` of `send`, which was handed to `scope`, is back in the composer after a restart,
    /// or went just before it. If it had waited the worker has it noted, and the next session
    /// would tell of it as not sent (`App::on_big_uploads_interrupted`).
    pub(in crate::app) fn not_lost(&mut self, send: u64, scope: &Scope, file: &Chosen) {
        if self.dispatched.contains_key(&send) {
            self.not_lost.push(NotLost {
                room_id: scope.0.clone(),
                name: crate::matrix::noted_name(&file.name),
                size: file.size,
            });
        }
    }

    /// No send that was out will be answered any more (a restart).
    pub(in crate::app) fn forget_answers(&mut self) {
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
}

impl App {
    /// Notes `files` of `scope`, waiting their turn, as under way in the worker, for the
    /// next start to tell of if the page closes first.
    pub(super) fn note_waiting(&self, scope: &Scope, files: Vec<WaitingFile>) {
        if !files.is_empty() {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Waiting {
                room_id: scope.0.clone(),
                files,
            }));
        }
    }

    /// The files of a deferred send are put away, not sent: no longer noted as waiting.
    pub(in crate::app) fn forget_waiting_files(&self, send: &DeferredSend) {
        self.forget_waiting(
            send.files
                .iter()
                .map(|file| WAITING_FILE + file.id)
                .collect(),
        );
    }

    /// `uploads` (uploads' numbers, or waiting files') are no longer noted as waiting.
    pub(super) fn forget_waiting(&self, uploads: Vec<u64>) {
        if !uploads.is_empty() {
            self.send_matrix(MatrixCmd::BigUpload(BigUploadCmd::Forget { uploads }));
        }
    }

    /// Uploads that wait their turn are noted as under way, once each (the worker notes
    /// the one that starts as it starts): one command for each conversation.
    pub(in crate::app) fn note_queued_uploads(&mut self) {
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
    pub(in crate::app) fn renote_big_uploads(&self) {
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

    /// At the start of a session: files that a closed or killed page, or the end of the
    /// terminal app, cut off, never sent, and how many more there were. Those that are back in
    /// the composer after a restart of the connection, or went just before it, are none of
    /// them. Told once the rooms are listed, so that the room has its name.
    pub(in crate::app) fn on_big_uploads_interrupted(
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
    pub(in crate::app) fn tell_interrupted_uploads(&mut self) {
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
}

#[cfg(test)]
mod tests;
