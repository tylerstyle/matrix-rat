//! The commands `rooms`, `send`, `send-file`, `download`, `read` and `listen`: each asks a running
//! `serve` and prints the answer, a line of JSON for each thing told.
//!
//! With `--from`, `read` and `listen` print only what counts as the user's ([`Sender`]). Messages
//! that name the user and do not count are noted on the standard error output, without a word of
//! what they say.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use super::{ClientError, Conn, With, fetch, give};
use crate::agent::keep::Folder;
use crate::agent::proto::{self, Msg, Standing, Trust};
use crate::agent::take::Taken;

/// `--from`: the accounts of the user (one or more), and how much it takes for a
/// message to count as that user's. Each account is held to that on its own.
#[derive(Clone, Copy)]
pub struct Sender<'a> {
    pub users: &'a [String],
    pub trust: Trust,
}

impl<'a> Sender<'a> {
    /// `--from` as it was given: `None` when it was not (no user: every message is
    /// printed).
    pub fn of(users: &'a [String], trust: Trust) -> Option<Self> {
        (!users.is_empty()).then_some(Self { users, trust })
    }
}

/// Hand-written: the accounts are private; how many there are is not.
impl std::fmt::Debug for Sender<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sender")
            .field("users", &self.users.len())
            .field("trust", &self.trust)
            .finish()
    }
}

/// What a message is to a command: printed without `--from`; with it, only what
/// counts as that user's, while what names the user and does not count is told apart
/// from what is someone else's.
fn standing<'a>(message: &'a Msg, from: Option<Sender<'_>>) -> Standing<'a> {
    match from {
        None => Standing::Theirs,
        Some(sender) => message.standing_among(sender.users, sender.trust),
    }
}

/// `matrix-rat rooms`: prints the rooms the account is in, a line of JSON each.
pub async fn rooms(socket: &Path, out: &mut impl Write) -> Result<(), ClientError> {
    for room in Conn::open(socket).await?.rooms().await? {
        let line = serde_json::to_string(&room)
            .map_err(|_| ClientError::Protocol("a room that cannot be written"))?;
        print_line(out, &line)?;
    }
    Ok(())
}

/// `matrix-rat send`: prints the id of the sent event as a line of JSON.
pub async fn send(
    socket: &Path,
    room: &str,
    text: &str,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let event_id = Conn::open(socket).await?.send(room, text, None).await?;
    let line = serde_json::json!({ "event_id": event_id }).to_string();
    print_line(out, &line)
}

/// `matrix-rat send-file`: sends a file and prints the id of its event as a line of
/// JSON.
pub async fn send_file(
    socket: &Path,
    room: &str,
    with: With<'_>,
    file: Taken,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let (_, event_id) = give(socket, room, with, file).await?;
    let line = serde_json::json!({ "event_id": event_id }).to_string();
    print_line(out, &line)
}

/// `matrix-rat download`: saves the file of a message of the user's in `folder` and
/// prints where, and what it is, as a line of JSON.
pub async fn download(
    socket: &Path,
    room: &str,
    event_id: &str,
    users: &[String],
    folder: &Arc<Folder>,
    out: &mut impl Write,
) -> Result<(), ClientError> {
    let (_, saved) = fetch(socket, room, event_id, users, folder).await?;
    let line = serde_json::to_string(&saved)
        .map_err(|_| ClientError::Protocol("a path that cannot be written"))?;
    print_line(out, &line)
}

/// `matrix-rat read`: prints the latest `limit` messages, oldest first, a line of
/// JSON each. With `from`: of what counts as that user's (from any of the accounts
/// named) among the latest
/// [`proto::READ_MAX`] of the room; if messages that name the user were left out
/// because they do not count, `notes` (standard error) is told how many, without a
/// word of what they say.
pub async fn read(
    socket: &Path,
    room: &str,
    limit: usize,
    from: Option<Sender<'_>>,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<(), ClientError> {
    let asked = if from.is_some() {
        proto::READ_MAX
    } else {
        limit
    };
    let (_, messages) = Conn::open(socket).await?.read(room, asked).await?;
    let mut kept: Vec<&Msg> = Vec::new();
    let mut left_out = 0usize;
    for message in &messages {
        match standing(message, from) {
            Standing::Theirs => kept.push(message),
            Standing::Doubted(_) => left_out += 1,
            Standing::Other => {}
        }
    }
    for message in &kept[kept.len().saturating_sub(limit)..] {
        print_message(out, message)?;
    }
    if left_out > 0 {
        let _ = writeln!(
            notes,
            "matrix-rat: {left_out} of the messages that name this user as sender were left \
             out: they could not be verified as theirs (read without --from to see them \
             and why; --allow-unverified takes them)"
        );
    }
    Ok(())
}

/// `matrix-rat listen`: prints every message that is new or has changed, a line of
/// JSON each, until the stream ends or nobody reads the output any more. With `from`:
/// only what counts as that user's; a message that names the user and does not count
/// is noted on `notes` (standard error) with the reason and nothing of what it says.
pub async fn listen(
    socket: &Path,
    room: &str,
    from: Option<Sender<'_>>,
    out: &mut impl Write,
    notes: &mut impl Write,
) -> Result<(), ClientError> {
    let mut listener = Conn::open(socket).await?.listen(room).await?;
    loop {
        let message = listener.next().await?;
        match standing(&message, from) {
            Standing::Theirs => match print_message(out, &message) {
                // `listen … | head -1`: done.
                Err(ClientError::Io(err)) if err.kind() == std::io::ErrorKind::BrokenPipe => {
                    return Ok(());
                }
                other => other?,
            },
            Standing::Doubted(why) => {
                let _ = writeln!(
                    notes,
                    "matrix-rat: a message that names this user as sender was left out: {why}"
                );
            }
            Standing::Other => {}
        }
    }
}

fn print_message(out: &mut impl Write, message: &Msg) -> Result<(), ClientError> {
    let line = serde_json::to_string(message)
        .map_err(|_| ClientError::Protocol("a message that cannot be written"))?;
    print_line(out, &line)
}

fn print_line(out: &mut impl Write, line: &str) -> Result<(), ClientError> {
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .map_err(ClientError::Io)
}

#[cfg(test)]
mod tests;
