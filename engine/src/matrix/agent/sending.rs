//! Sending a text for a client: past the send queue, because the caller wants to know now whether
//! the server has it, and through the door that everything asks which goes out that way
//! ([`crate::matrix::direct`]).
//!
//! An answer, an edit and a reaction are in `single.rs`, a file is in `upload.rs`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use matrix_sdk::Room;
use matrix_sdk::ruma::events::room::message::RoomMessageEventContent;

use super::number;
use crate::agent::retry::RetryKey;
use crate::matrix::direct::{Blocked, Door, GivenUp, PATIENCE};

/// How long the server may take to accept a message.
pub(super) const SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// `text` as the message it is sent as: with the app's own Markdown, and without its
/// slash commands (a text that starts with a slash is a text).
pub(super) fn content_of(text: &str) -> Result<RoomMessageEventContent> {
    crate::matrix::rooms::content(&crate::format::message(text))
}

/// Sends `text` and waits for the server to accept it. Not through the send queue:
/// the caller wants to know now, not to have it tried again later.
pub(super) async fn send_text(
    door: &Door,
    room: &Room,
    text: &str,
    key: Option<&RetryKey>,
) -> Result<String> {
    send_content(door, room, content_of(text)?, key).await
}

/// The same for a message that is made already; also with a `key` that its client may come
/// back with.
pub(super) async fn send_content(
    door: &Door,
    room: &Room,
    content: RoomMessageEventContent,
    key: Option<&RetryKey>,
) -> Result<String> {
    let send = room
        .send(content)
        .with_transaction_id(number::of(room.room_id(), key));
    may_go(door.before_direct(room, PATIENCE).await)?;
    let sent = answer(
        door.send(SEND_TIMEOUT, send.into_future()).await,
        "the message may or may not have been sent",
    )?
    .context("could not send")?;
    Ok(sent.response.event_id.to_string())
}

/// What the client is told if the door lets nothing out: that nothing was sent.
pub(super) fn may_go(open: Result<(), Blocked>) -> Result<()> {
    open.map_err(|blocked| anyhow!("nothing was sent: {blocked}"))
}

/// What the server answered to something that was sent, or that nobody knows (`unsure`).
pub(super) fn answer<T>(sent: Result<T, GivenUp>, unsure: &'static str) -> Result<T> {
    sent.map_err(|given_up| match given_up {
        GivenUp::TimedOut => anyhow!("timed out; {unsure}"),
        GivenUp::Fenced => anyhow!("{}; {unsure}", Blocked::Fenced),
    })
}

#[cfg(test)]
mod tests;
