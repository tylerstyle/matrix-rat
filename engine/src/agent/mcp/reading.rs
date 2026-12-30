//! What an agent reads without waiting: the newest messages, a page of older ones, a file of
//! the user's.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::Server;
use super::arguments::{event, only, optional_event};
use super::ledger::Anchor;
use super::look::{CATCH_UP, Newest};
use crate::agent::client::{self, Conn};
use crate::agent::keep::Folder;
use crate::agent::proto;

/// What `read_messages` says besides, once, when nobody can read on in a gap.
const GAP_LOST: &str = ". The part of the room before it that you had not read cannot be read \
                        any more; it is not told as a gap again";

impl Server {
    /// Where files go, and whose: both have to be set up.
    pub(super) fn folder(&self) -> Option<(&Arc<Folder>, &[String])> {
        self.config.media.as_ref().zip(self.config.user())
    }

    pub(super) async fn download_media(
        &self,
        arguments: &Map<String, Value>,
    ) -> Result<Value, String> {
        let Some((folder, users)) = self.folder() else {
            return Err(
                "this server is set up without a folder for files (--media-dir with --from): \
                 it downloads nothing"
                    .to_owned(),
            );
        };
        only(arguments, &["event_id"])?;
        let event_id = event(arguments, "download_media")?;
        let (room_id, saved) =
            client::fetch(&self.config.socket, &self.room(), event_id, users, folder)
                .await
                .map_err(|err| self.told(err))?;
        self.pin(&room_id);
        serde_json::to_value(&saved).map_err(|_| "the file's path cannot be written".to_owned())
    }

    /// The messages before one that the agent names. They are shown, and that is all:
    /// what a wait takes for new is told by what is known of the room's end, without
    /// holes (see [`Ledger`](super::ledger::Ledger)), and an older page would be such a hole's far side.
    /// Whatever of it is owed to the agent stays owed. Only a gap that it leads through
    /// is noted as read.
    async fn older_messages(&self, before: &str, limit: usize) -> Result<Value, String> {
        let asked = Conn::open(&self.config.socket)
            .await
            .map_err(|err| self.told(err))?
            .page(&self.room(), before, limit)
            .await;
        let (room_id, mut page) = asked.map_err(|err| {
            let lost = self.lose_gap(before, &err);
            let told = self.told(err);
            if lost { told + GAP_LOST } else { told }
        })?;
        self.pin(&room_id);
        self.bring_up_to_date(&room_id, &mut page.messages).await;
        self.shown_back(&page.messages);
        // (A page that holds no message is not the room's beginning, also where nothing is
        // missing: it says from where to go on.)
        let open = self.read_back(before, &page).or(page.next);
        let mut answer = json!({ "messages": self.all_shown(&page.messages) });
        self.tell_gap(&mut answer, open, false);
        Ok(answer)
    }

    pub(super) async fn read_messages(
        &self,
        arguments: &Map<String, Value>,
    ) -> Result<Value, String> {
        only(arguments, &["limit", "before_event_id"])?;
        let limit = match arguments.get("limit") {
            None | Some(Value::Null) => proto::READ_DEFAULT,
            Some(limit) => limit
                .as_u64()
                .filter(|limit| (1..=proto::READ_MAX as u64).contains(limit))
                .ok_or_else(|| {
                    format!(
                        "\"limit\" must be a whole number from 1 to {}",
                        proto::READ_MAX
                    )
                })? as usize,
        };
        if let Some(before) = optional_event(arguments, "before_event_id")? {
            return self.older_messages(before, limit).await;
        }
        // All a look takes, whatever is asked for: what is known of the room has no
        // holes then (see `Ledger`).
        let mut newest = self
            .newest(Instant::now() + CATCH_UP)
            .await
            .map_err(|err| self.told(err))?;
        self.pin(&newest.room_id);
        let mut shown_from = newest.messages.len().saturating_sub(limit);
        if newest.unsure {
            // What is shown is read, whatever it is, and the rest is for the agent to read.
            self.take_from(&mut newest, shown_from);
            shown_from = 0;
        }
        let look = self.look(&newest);
        let Newest {
            room_id,
            mut messages,
            paged,
            ..
        } = newest;
        // Where the room had been seen up to, among what was read.
        let seen = self.seen();
        let seen_at = seen.as_ref().and_then(|Anchor::After(id)| {
            messages.iter().position(|message| message.event_id == *id)
        });
        // What the agent has not had: a wait hands it over, unless it is shown now. (What
        // came after the point the room was seen up to, what turned up before it
        // among the messages seen, and what names the user as its sender and does
        // not count as theirs yet.) Said before anything is waited for: this call can be
        // cancelled, and all of it is known by now.
        for (at, message) in messages.iter().enumerate() {
            let unseen = match (&seen, seen_at) {
                (None, _) => false,
                (Some(_), Some(seen_at)) => at > seen_at || look.came_since[at],
                // The point is not among what was read (see `wait_part`): so much
                // came since, or the point is gone.
                (Some(_), None) => look.came_since[at],
            };
            match self.weigh(message) {
                Ok(()) if unseen => self.owe(message, messages.get(at + 1)),
                // (Not what the room held before the agent looked at it for the
                // first time: a wait takes that for seen, too.)
                Err(Some(_)) if unseen => self.doubt(message, false),
                _ => {}
            }
        }
        let mut messages = messages.split_off(shown_from);
        let paged = paged.saturating_sub(shown_from);
        self.bring_up_to_date(&room_id, &mut messages[..paged])
            .await;
        self.hand(&messages);
        // The newest of the room is among them: all of it has been seen now.
        if let Some(newest) = messages.last() {
            self.set_seen(Anchor::After(newest.event_id.clone()));
        }
        let mut answer = json!({ "messages": self.all_shown(&messages) });
        let owed = self.still_owed();
        if owed > 0 {
            answer["earlier_messages_not_shown"] = owed.into();
        }
        Self::tell_doubted(&mut answer, self.doubted_unshown().len());
        self.tell_gap(&mut answer, None, look.blank);
        Ok(answer)
    }
}

#[cfg(test)]
mod tests;
