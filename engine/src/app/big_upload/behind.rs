//! Small files that were picked after a large one, or sent after it in the same conversation: they wait
//! until it is through, so that all arrive in the order they were picked.

use super::noted::WAITING_FILE;
use super::{BigUpload, BigUploads};
use crate::app::App;
use crate::app::attach::Scope;
use crate::files::Source;
use crate::format::Outgoing;
use crate::images::human_size;
use crate::matrix::WaitingFile;
use crate::model::{LocalUpload, Message, SendState};
use crate::upload::Chosen;

/// One in-memory file inside a [`DeferredSend`], with its own cancellable `"◌ waiting"`
/// stand-in id and pick-order sequence number (`uploads N3`).
pub(in crate::app) struct DeferredFile {
    pub(super) id: u64,
    pub(super) order: u64,
    pub(in crate::app) chosen: Chosen,
    pub(in crate::app) outgoing: crate::matrix::OutgoingFile,
}

/// A `SendFiles` group with stand-ins. In the browser an in-memory one that appeared *after* a
/// `Source::Picked` file (in the same mixed send or a later Send in the same scope): it waits
/// until that preceding big upload finishes, so files arrive in the room in pick order (`H3-2`,
/// `uploads N1`, `N3`, `N4`). Any other goes to the worker at once.
pub(in crate::app) struct DeferredSend {
    /// The big upload picked before it, whose end it waits for.
    pub(super) waits_for: Option<u64>,
    /// The worker has its files noted as waiting ([`WaitingFile`]).
    pub(in crate::app) noted: bool,
    pub(in crate::app) send_id: u64,
    pub(in crate::app) scope: Scope,
    pub(in crate::app) thread_root: Option<String>,
    pub(super) encrypted: bool,
    pub(super) sender: String,
    pub(super) sender_id: Option<String>,
    pub(super) time: String,
    /// The day the send started on, shared with messages around it (S1 dates).
    pub(super) date: jiff::civil::Date,
    pub(super) sent_at: Option<u64>,
    pub(in crate::app) files: Vec<DeferredFile>,
    pub(in crate::app) caption: Option<Outgoing>,
    pub(in crate::app) reply_to: Option<String>,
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
    pub(super) fn messages(&self, reading: bool) -> impl Iterator<Item = (u64, Message)> + '_ {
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

impl BigUploads {
    /// Takes the sends that wait (a restart hands them back to the composer: the worker
    /// never had them). Of those it had nothing is shown any more either.
    pub(in crate::app) fn take_deferred(&mut self) -> Vec<DeferredSend> {
        self.read_now.clear();
        self.asked.clear();
        std::mem::take(&mut self.deferred)
    }

    /// Some file that waits, or is with the worker, may have a stand-in.
    pub(in crate::app) fn shows_deferred(&self) -> bool {
        !self.deferred.is_empty() || !self.read_now.is_empty()
    }
}

impl App {
    /// Id of the most recently queued/running big upload in `scope`, so a later Send in
    /// the same conversation chains behind it instead of overtaking spilled files
    /// (`uploads N4`).
    pub(in crate::app) fn last_pending_big_upload_in(&self, scope: &Scope) -> Option<u64> {
        self.big_uploads
            .list
            .iter()
            .rev()
            .find(|upload| upload.scope == *scope && upload.running())
            .map(|upload| upload.id)
    }

    /// Id of the last deferred in-memory `SendFiles` run waiting on `upload_id`, so a
    /// subsequent Send's `Picked` file waits for that deferred run before starting (`R3-3`).
    pub(in crate::app) fn last_deferred_send_after(&self, upload_id: u64) -> Option<u64> {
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
    pub(in crate::app) fn defer_small_send(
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

    /// When a queued or failed upload at `removed_at` is removed, re-points any deferred
    /// in-memory followers to an earlier still-running upload in the same scope (if one
    /// exists), flushing them immediately only when no earlier running upload remains
    /// (`R3-4`).
    pub(super) fn repoint_or_flush_deferred_after(
        &mut self,
        removed_at: usize,
        upload: &BigUpload,
    ) {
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
    pub(super) fn flush_deferred_after(&mut self, upload_id: u64) {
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
}

#[cfg(test)]
mod tests;
