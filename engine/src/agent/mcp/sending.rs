//! What an agent says in the room: a message, a file, a change of its own message, a reaction.
//! Whatever it writes begins with its signature.

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::task;

use super::Server;
use super::arguments::{event, only, optional_event, retry_key};
use super::ledger::Anchor;
use super::look::Newest;
use crate::agent::client::{self, ClientError, Conn, With};
use crate::agent::proto;
use crate::agent::take::Taken;

/// How long the disk may take to give a file.
const READ_WAIT: Duration = Duration::from_secs(30);

impl Server {
    /// The text of a message with the agent's signature before it.
    fn signed(&self, tool: &str, arguments: &Map<String, Value>) -> Result<String, String> {
        let Some(text) = arguments.get("text").and_then(Value::as_str) else {
            return Err(format!("{tool} needs \"text\" (a string)"));
        };
        if crate::text::is_blank(&proto::clean_outgoing(text)) {
            return Err("\"text\" is empty".to_owned());
        }
        self.sign("text", text)
    }

    /// `text`, which is the argument `name` of a tool, with the agent's signature.
    fn sign(&self, name: &str, text: &str) -> Result<String, String> {
        let signed = format!("{}{text}", proto::signature(&self.config.name));
        if proto::check_text(&signed).is_err() {
            return Err(format!(
                "\"{name}\" is too long: at most {} bytes with the signature",
                proto::MAX_TEXT
            ));
        }
        Ok(signed)
    }

    /// Before the first thing that is said in the room: `serve` says which room it is,
    /// what is there now has been passed, and what comes after the question is what a
    /// wait is for.
    async fn look_first(&self, conn: &mut Conn) -> Result<(), String> {
        if self.seen().is_some() {
            return Ok(());
        }
        let (room_id, newest) = conn
            .read(&self.room(), proto::READ_MAX)
            .await
            .map_err(|err| self.told(err))?;
        self.pin(&room_id);
        let newest = Newest::read(room_id, newest);
        self.look(&newest);
        if let Some(newest) = newest.messages.last() {
            self.set_seen(Anchor::After(newest.event_id.clone()));
        }
        Ok(())
    }

    /// The agent said something, which became `event_id`: what it was told of a tool.
    fn sent(&self, event_id: String) -> Value {
        // Nothing was shown before (an empty room, or its messages could not be
        // loaded): the question itself is where the room has been seen up to.
        if self.seen().is_none() {
            self.set_seen(Anchor::After(event_id.clone()));
        }
        json!({ "sent": true, "event_id": event_id })
    }

    pub(super) async fn send_message(
        &self,
        arguments: &Map<String, Value>,
    ) -> Result<Value, String> {
        only(arguments, &["text", "reply_to", "retry_key"])?;
        let signed = self.signed("send_message", arguments)?;
        let reply_to = optional_event(arguments, "reply_to")?;
        let key = retry_key(arguments)?;
        let mut conn = Conn::open(&self.config.socket)
            .await
            .map_err(|err| self.told(err))?;
        self.look_first(&mut conn).await?;
        let event_id = match reply_to {
            None => conn.send(&self.room(), &signed, key.as_ref()).await,
            Some(answered) => {
                conn.reply(&self.room(), answered, &signed, key.as_ref())
                    .await
            }
        }
        .map_err(|err| self.told(err))?;
        Ok(self.sent(event_id))
    }

    pub(super) async fn send_media(&self, arguments: &Map<String, Value>) -> Result<Value, String> {
        let Some(folders) = &self.config.send else {
            return Err(
                "this server is set up without a folder to send files from (--send-dir): it \
                 sends no file"
                    .to_owned(),
            );
        };
        only(arguments, &["path", "caption", "reply_to", "retry_key"])?;
        let Some(path) = arguments.get("path").and_then(Value::as_str) else {
            return Err("send_media needs \"path\" (a string)".to_owned());
        };
        let caption = match arguments.get("caption") {
            None | Some(Value::Null) => None,
            // One that says nothing is none.
            Some(Value::String(said)) => (!crate::text::is_blank(&proto::clean_outgoing(said)))
                .then(|| self.sign("caption", said))
                .transpose()?,
            Some(_) => return Err("\"caption\" must be a string".to_owned()),
        };
        let reply_to = optional_event(arguments, "reply_to")?;
        let key = retry_key(arguments)?;
        let place = self.files.clone().acquire_owned();
        let Ok(Ok(place)) = tokio::time::timeout(client::UPLOAD, place).await else {
            return Err("too many files are being sent; try again".to_owned());
        };
        // On a thread that may wait for the disk. The place goes along: a disk that does
        // not answer holds that thread, and must not get one for every call.
        let (folders, path) = (folders.clone(), path.to_owned());
        let read = task::spawn_blocking(move || (folders.take(&path), place));
        let Ok(Ok((read, _place))) = tokio::time::timeout(READ_WAIT, read).await else {
            return Err("the file could not be read in time; nothing was sent".to_owned());
        };
        let file: Taken = read.map_err(|why| format!("nothing was sent: {}", why.message()))?;
        if self.seen().is_none() {
            let mut conn = Conn::open(&self.config.socket)
                .await
                .map_err(|err| self.told(err))?;
            self.look_first(&mut conn).await?;
        }
        let signature = proto::signature(&self.config.name);
        let with = With {
            signature: Some(&signature),
            caption: caption.as_deref(),
            reply_to,
            key: key.as_ref(),
        };
        let (room_id, event_id) = client::give(&self.config.socket, &self.room(), with, file)
            .await
            .map_err(|err| {
                // (Without a key the agent has to look into the room first.)
                if key.is_some() && matches!(err, ClientError::Unsure) {
                    "matrix-rat serve did not say whether the file was sent: call again with the \
                     same retry_key and the same file, and it is there once"
                        .to_owned()
                } else {
                    self.told(err)
                }
            })?;
        self.pin(&room_id);
        Ok(self.sent(event_id))
    }

    pub(super) async fn edit_message(
        &self,
        arguments: &Map<String, Value>,
    ) -> Result<Value, String> {
        only(arguments, &["event_id", "text", "retry_key"])?;
        let event_id = event(arguments, "edit_message")?;
        let signed = self.signed("edit_message", arguments)?;
        let key = retry_key(arguments)?;
        let room_id = Conn::open(&self.config.socket)
            .await
            .map_err(|err| self.told(err))?
            // `serve` checks that the message begins with this agent's signature: it
            // sees what the message says now, and the account's name says nothing about
            // which agent wrote it.
            .edit(
                &self.room(),
                event_id,
                &proto::signature(&self.config.name),
                &signed,
                key.as_ref(),
            )
            .await
            .map_err(|err| self.told(err))?;
        self.pin(&room_id);
        Ok(json!({ "edited": true, "event_id": event_id }))
    }

    pub(super) async fn react(&self, arguments: &Map<String, Value>) -> Result<Value, String> {
        only(arguments, &["event_id", "key"])?;
        let event_id = event(arguments, "react")?;
        let Some(key) = arguments.get("key").and_then(Value::as_str) else {
            return Err("react needs \"key\" (a string)".to_owned());
        };
        proto::check_key(key).map_err(|refusal| refusal.message)?;
        let (room_id, already) = Conn::open(&self.config.socket)
            .await
            .map_err(|err| self.told(err))?
            .react(&self.room(), event_id, key)
            .await
            .map_err(|err| self.told(err))?;
        self.pin(&room_id);
        Ok(json!({ "reacted": true, "already": already }))
    }
}

#[cfg(test)]
mod tests;
