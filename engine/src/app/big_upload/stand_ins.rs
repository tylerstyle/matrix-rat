//! What the conversation shows of files that are not there yet: a line for each at its end, with how far
//! it is. And the bar in the status line.

use super::{BigUpload, BigUploads, Phase};
use crate::app::App;
use crate::app::unsure::MAYBE_SENT;
use crate::format::Outgoing;
use crate::images::human_size;
use crate::model::{LocalUpload, Message, SendState, time_and_day};

/// What a failure adds: how to try again, and what a reload does.
const AGAIN: &str = "try again while this page is open; after a reload, attach the file again";

impl BigUpload {
    /// Its stand-in in the conversation.
    pub(super) fn message(&self) -> Message {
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

impl BigUploads {
    /// Writes the times of the stand-ins again: the user's time zone is another one.
    pub(in crate::app) fn tell_times(&mut self, now: &jiff::ZonedDateTime) {
        let large = (self.list.iter_mut())
            .map(|upload| (upload.sent_at, &mut upload.time, &mut upload.date));
        let small =
            (self.deferred.iter_mut()).map(|send| (send.sent_at, &mut send.time, &mut send.date));
        for (sent_at, time, date) in large.chain(small) {
            if let Some(when) = sent_at.and_then(time_and_day) {
                (*time, *date) = when;
            }
        }
        for read in &mut self.read_now {
            for file in &mut read.files {
                file.message.tell_times(now);
            }
        }
    }
}

impl App {
    /// Big uploads on their way, for the status line's bar: the room each goes to (its
    /// index), and bytes sent and in all where it is uploading.
    pub(in crate::app) fn big_upload_progress(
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
    /// deferred in-memory files waiting behind them).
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
    pub(in crate::app) fn with_big_uploads(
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

    /// Shows the big uploads as they are now: their stand-ins at the end of the open
    /// conversation, the selection and a reply staying on their messages.
    pub(in crate::app) fn show_big_uploads(&mut self) {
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

#[cfg(test)]
mod tests;
