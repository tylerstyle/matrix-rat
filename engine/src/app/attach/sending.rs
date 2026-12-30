//! Enter with files waiting: they are looked at, and handed to the worker with the text as their caption.
//! How many sends may be out is here as well. What the worker says of them is in `answers.rs`.

use super::{Handed, Scope, on_disk};
use crate::app::{App, ComposeMode};
use crate::format::Outgoing;
use crate::images::human_size;
use crate::matrix::MatrixCmd;
use crate::model::{ItemRef, Message, OWN_NAME};
use crate::upload::{Chosen, Source};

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

impl App {
    /// Enter with files waiting: sends them, the text as the caption of the first.
    /// False if no files are waiting.
    pub(in crate::app) fn send_attachments(&mut self) -> bool {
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
        self.fs_queries.pending_send = Some(crate::app::fs_query::PendingSendAttachments {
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
        self.dispatch_fs_query(crate::app::fs_query::FsQuery {
            id,
            kind: crate::app::fs_query::FsQueryKind::SendAttachmentsCheck { paths },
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

    pub(in crate::app) fn finish_send_attachments_check(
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
                                crate::app::drafts::Hand::Big(id),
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
                        crate::app::drafts::Hand::Files(send_id),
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
    pub(in crate::app) fn dispatch_deferred_send(
        &mut self,
        item: crate::app::big_upload::DeferredSend,
    ) {
        if self.logged_out
            || item.files.is_empty()
            || !self.rooms.iter().any(|room| room.id == item.scope.0)
        {
            // Not sent: no longer noted as waiting.
            self.forget_waiting_files(&item);
            // Its caption, held as the draft since Enter, goes back where it was written
            // (quietly after a logout; with a word only, where the room is gone).
            self.draft_not_sent(
                crate::app::drafts::Hand::Files(item.send_id),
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
}

#[cfg(test)]
mod tests;
