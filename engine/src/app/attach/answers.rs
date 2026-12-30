//! What became of files that were sent, as the worker tells it: they are in the send queue, or were taken
//! out by the user, or were refused and are back in the composer with their caption. Also after the
//! worker has crashed.

use super::{FilesBack, Handed, Scope};
use crate::app::App;
use crate::model::ItemRef;
use crate::upload::Source;

/// Del on a file that is being written into the send queue, which takes a moment. In the queue it is
/// a message on its way, and Del cancels it there. (A phone's two lines hold all of it.)
pub(super) const TOO_LATE_TO_TAKE_OUT: &str =
    "This file is just being sent; cancel it again in a moment";

impl App {
    /// How it went with the file at `at` of a send that goes on: it is in the send queue, or
    /// it was refused. That one is back in the composer it was sent from, behind whatever was
    /// attached there since, whose caption stays its own; the text there is left alone. The
    /// caption it was sent with went with the first file. One line names the first that was
    /// refused, with the reason, and counts the others.
    pub(in crate::app) fn on_file_of_send(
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
            self.draft_queued(crate::app::drafts::Hand::Files(send));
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
    pub(in crate::app) fn on_file_taken_out(&mut self, send: u64, at: usize, taken: bool) {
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
    pub(in crate::app) fn note_file_back(&mut self, scope: Scope, file: Source) {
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
    pub(in crate::app) fn look_at_files_back(&mut self, input: crate::app::typed::Input) {
        let Some(back) = &self.attach.back else {
            return;
        };
        if self.attach_scope().as_ref() != Some(&back.scope) || self.has_looked(back.since, input) {
            self.attach.back = None;
        }
    }

    /// The files that came back into the open conversation's composer by themselves, if the
    /// user has not had a look at them yet.
    pub(super) fn files_back_unseen(&self) -> Option<&[Source]> {
        let back = self.attach.back.as_ref()?;
        (self.attach_scope().as_ref() == Some(&back.scope)).then_some(back.files.as_slice())
    }

    /// The worker could not send the first of a send's files, the one the caption (and a
    /// reply) belonged to, and so sent none: they wait again, and so does the caption,
    /// above anything written since (`App::draft_not_sent`).
    pub(in crate::app) fn on_files_not_sent(&mut self, send: u64, reason: &str) {
        self.files_back(send, &format!("{reason}. Nothing was sent"));
    }

    /// The files of `send` wait again, with their caption. The user is told `said`.
    pub(in crate::app) fn files_back(&mut self, send: u64, said: &str) {
        // While the worker crashes, the crash's rescue gives them back with the others.
        if self.worker_crashing && self.attach.is_out(send) {
            return;
        }
        self.big_uploads.told_of(send, None);
        let hand = crate::app::drafts::Hand::Files(send);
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
    pub(in crate::app) fn return_handed_files_on_restart(&mut self) -> bool {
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
    pub(in crate::app) fn on_files_sent(&mut self, send: u64) {
        if let Some(handed) = self.attach.handed.remove(&send) {
            // (What it told of before may be counted by now, or at the server.)
            if handed.went_untold(handed.files.len()) {
                self.queued.went_over(&handed.scope.0);
            }
            self.went_as_it_crashed(send, &handed, handed.files.len());
        }
        self.sweep_attachments();
        self.draft_queued(crate::app::drafts::Hand::Files(send));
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
    pub(in crate::app) fn on_files_partly_sent(&mut self, send: u64, from: usize, reason: &str) {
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
    pub(in crate::app) fn files_partly_back(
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
            self.draft_queued(crate::app::drafts::Hand::Files(send));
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
        self.draft_queued(crate::app::drafts::Hand::Files(send));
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

#[cfg(test)]
mod tests;
