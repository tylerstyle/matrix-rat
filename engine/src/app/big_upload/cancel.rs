//! The user takes a file back that is on its way (Del), or tries one again that failed. And what goes
//! with a room that is gone from the list.

use super::Phase;
use super::noted::WAITING_FILE;
use super::with_worker::Asked;
use crate::app::App;
use crate::app::drafts::Hand;
use crate::app::unsure::MAYBE_SENT;
use crate::matrix::{BigUploadCmd, MatrixCmd};
use crate::model::{LocalUpload, SendState};

impl App {
    /// The big upload whose stand-in is the message at `index` of those shown.
    pub(super) fn big_upload_at(&self, index: usize) -> Option<LocalUpload> {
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
    pub(in crate::app) fn drop_big_upload_at(&mut self, index: usize) -> bool {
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
    pub(in crate::app) fn file_taken_out(&mut self, name: &str, emptied: Option<u64>, tell: bool) {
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
    pub(in crate::app) fn retry_big_upload_at(&mut self, index: usize) -> bool {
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

    /// A room is gone from the list: its uploads stop, and nothing of them is sent. The
    /// worker is told of the failed ones too, so that it forgets them as under way.
    pub(in crate::app) fn forget_big_uploads(&mut self, room_id: &str) {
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
}

#[cfg(test)]
mod tests;
