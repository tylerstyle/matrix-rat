//! Large files go up one at a time, in the order they were picked: which is next, handing it to the
//! worker, and what the worker says of it.

use super::{BigUpload, Phase};
use crate::app::App;
use crate::app::attach::Scope;
use crate::app::drafts::Hand;
use crate::app::unsure::{LAST_MESSAGE, maybe_sent};
use crate::files::Source;
use crate::format::Outgoing;
use crate::matrix::{BigUploadCmd, BigUploadState, BigUploadUpdate, MatrixCmd};
use crate::model::OWN_NAME;
use crate::upload::Chosen;

impl App {
    /// Queues one big/spilled file to send to `scope` in pick order, returning its
    /// assigned upload id. Callers finish by invoking [`Self::pump_big_uploads`] and
    /// [`Self::show_big_uploads`] so at most one big upload runs on the worker at a time
    /// (`H3-1`, `H3-2`).
    pub(in crate::app) fn queue_big_upload(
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

    /// Starts the next queued big upload when no other big upload is active on the worker
    /// (concurrency = 1, FIFO in pick order per scope; `H3-1`, `R3-3`).
    pub(in crate::app) fn pump_big_uploads(&mut self) {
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
    pub(in crate::app) fn on_big_upload_send_finished(&mut self, send_id: u64) {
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
    pub(super) fn own_name_in(&self, room_id: &str) -> String {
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
    pub(in crate::app) fn on_big_upload(&mut self, update: BigUploadUpdate) {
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
}

#[cfg(test)]
mod tests;
