//! Files over a connection: a `download` says which message it is before a byte is fetched, and an
//! `upload` says that it wants the bytes before one is taken. Both end when the client goes away,
//! and both have a time limit for the whole of it.

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;

use super::closing;
use super::connection::{refuse, say};
use super::handle::{HubHandle, Transfer};
use crate::agent::proto::{self, Code, LineReader, Read, Refusal, Trust, Upload};
use crate::agent::{filetype, retry};
use crate::matrix::{FileToSend, Found};

/// A `download`: says which message it is, waits for the client to want its file, and
/// only then fetches it and hands it over. `false` if this was the connection's last
/// word: the client is gone, does not read, or said something else than it could.
///
/// The client judges whose message it is, by the users it was started with, which
/// `serve` does not know. What `serve` can judge itself it does as well: no file goes
/// out that is not from a verified sender, whatever the client asks for.
pub(super) async fn download<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    hub: &HubHandle,
    room: String,
    event_id: String,
) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let limits = &hub.limits;
    let until = Instant::now() + limits.transfer;
    let (room_id, found) = match hub.find(room, event_id, until).await {
        Ok(found) => found,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    let Found {
        message,
        name,
        file,
    } = *found;
    let line = proto::found_line(&room_id, &message, name.as_deref());
    if !say(writer, &line, limits).await {
        return false;
    }
    let mut closed = hub.closed.clone();
    let wanted = tokio::select! {
        wanted = lines.next(Some(limits.line), Some(limits.line)) => wanted,
        () = closing(&mut closed) => return false,
    };
    match wanted {
        Ok(Read::Line(line)) if proto::is_fetch(&line) => {}
        Ok(Read::Line(_)) => {
            let refusal = Refusal::bad("the message was told: ask for its file, or go away");
            say(writer, &refusal.line(), limits).await;
            return false;
        }
        // Turned down: nothing was fetched, and nothing will be.
        Ok(Read::Eof | Read::Idle | Read::Stalled | Read::TooLong | Read::Invalid) | Err(_) => {
            return false;
        }
    }
    if message.doubt(Trust::Verified).is_some() {
        let refusal = Refusal::new(
            Code::Failed,
            "the message is not from a verified sender; its file is not handed over",
        );
        return refuse(writer, &refusal, limits).await;
    }
    let file = match file {
        Ok(file) => file,
        Err(reason) => return refuse(writer, &Refusal::failed(reason), limits).await,
    };
    // From here on the client has nothing to say. Whatever comes from it, its end above
    // all, stops the transfer.
    let fetched = tokio::select! {
        fetched = hub.fetch(file, until) => fetched,
        () = lines.stirs() => return false,
    };
    let Transfer { bytes, place } = match fetched {
        Ok(transfer) => transfer,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    // All of a long text is looked at to call it one: off this thread.
    let typed = tokio::task::spawn_blocking(move || {
        let mime = filetype::of(&bytes).mime;
        (bytes, mime)
    });
    let Ok((bytes, mime)) = typed.await else {
        let refusal = Refusal::failed("could not look at the file");
        return refuse(writer, &refusal, limits).await;
    };
    let hand_over = async {
        say(writer, &proto::file_line(bytes.len(), mime), limits).await
            && proto::write_bytes(writer, &bytes, limits.write)
                .await
                .is_ok()
    };
    let handed = tokio::select! {
        // Out of time half-way: the connection ends, which says that this is no file.
        handed = tokio::time::timeout_at(until, hand_over) => handed.unwrap_or(false),
        () = lines.stirs() => false,
    };
    drop(place);
    handed
}

/// An `upload`: finds the room and a place for the file, says that its bytes are
/// wanted, takes exactly as many as were stated, and has them sent. `false` if this was
/// the connection's last word: the client is gone, does not read, or sent something else
/// than it said it would. Then nothing is sent, as long as the file's message is not
/// with the server already. A refusal before the bytes were taken is the last word too:
/// if they come all the same, they must not be read as requests.
pub(super) async fn upload<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    hub: &HubHandle,
    about: Upload,
) -> bool
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let limits = &hub.limits;
    let until = Instant::now() + limits.upload;
    let Upload {
        room,
        name,
        bytes: count,
        signature,
        caption,
        reply_to,
        key,
    } = about;
    let mut closed = hub.closed.clone();
    let taken = async {
        // Until the bytes are wanted the client has nothing to say; one that is gone
        // needs no place.
        let early = || Refusal::bad("something came before the file was wanted");
        let (room_id, place) = tokio::select! {
            made = hub.make_room(room, until) => made?,
            () = lines.stirs() => return Err(early()),
        };
        if lines.has_stirred().await {
            return Err(early());
        }
        if !say(writer, &proto::wants_line(&room_id, count), limits).await {
            return Err(Refusal::new(Code::Timeout, "the answer was not read"));
        }
        let bytes = tokio::select! {
            bytes = tokio::time::timeout_at(until, lines.bytes(count, limits.write)) => {
                bytes.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))
            }
            () = closing(&mut closed) => return Err(Refusal::stopping()),
        };
        match bytes {
            Ok(_) if lines.has_stirred().await => {
                Err(Refusal::bad("more came than the bytes that were stated"))
            }
            Ok(bytes) => Ok((room_id, place, bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => Err(Refusal::new(
                Code::Timeout,
                "the bytes of the file did not come in time",
            )),
            Err(_) => Err(Refusal::bad("fewer bytes came than were stated")),
        }
    };
    let (room_id, place, bytes) = match taken.await {
        Ok(taken) => taken,
        Err(mut refusal) => {
            refusal.message.push_str("; nothing was sent");
            say(writer, &refusal.line(), limits).await;
            return false;
        }
    };
    let file = Box::new(FileToSend {
        name,
        bytes,
        signature,
        caption: caption.as_deref().map(proto::clean_outgoing),
        reply_to,
        key,
        place,
    });
    let (file, mark) = match marked(file).await {
        Ok(marked) => marked,
        Err(refusal) => return refuse(writer, &refusal, limits).await,
    };
    // The client waits for the answer and has nothing to say until then. Whatever comes
    // from it, its end above all, stops the sending.
    let sent = tokio::select! {
        sent = hub.upload(room_id, file, mark, until) => sent,
        () = lines.stirs() => {
            hub.give_up().await;
            return false;
        }
    };
    match sent {
        Ok(event_id) => say(writer, &proto::sent_line(&event_id), limits).await,
        Err(mut refusal) => {
            if matches!(refusal.code, Code::Timeout | Code::Stopping) {
                hub.give_up().await;
                refusal
                    .message
                    .push_str("; the file may or may not have been sent");
            }
            refuse(writer, &refusal, limits).await
        }
    }
}

/// `file`, and what it is known by when it comes again, if its client means to repeat it.
async fn marked(file: Box<FileToSend>) -> Result<(Box<FileToSend>, Option<u64>), Refusal> {
    if file.key.is_none() {
        return Ok((file, None));
    }
    // All of its bytes are looked at: off this thread.
    tokio::task::spawn_blocking(move || {
        let about = (&file.name, &file.signature, &file.caption, &file.reply_to);
        let mark = retry::mark((about, &file.bytes));
        (file, Some(mark))
    })
    .await
    .map_err(|_| Refusal::failed("could not look at the file; nothing was sent"))
}

#[cfg(test)]
mod tests;
