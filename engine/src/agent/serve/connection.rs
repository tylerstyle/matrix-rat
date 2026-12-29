//! One client's connection: its request lines are read, asked of the hub and answered, one after
//! the other, until it goes away, says nothing for too long, or sends what cannot be read. A
//! `listen` is the last request of its connection: from then on it hears the room's news.
//!
//! A file on its way in or out is in `files.rs`.

use tokio::io::{AsyncRead, AsyncWrite};

use super::files::{download, upload};
use super::handle::HubHandle;
use super::listeners::{Listening, News};
use super::{Limits, closing};
use crate::agent::proto::{self, Code, LineReader, Page, Read, Refusal, Request};

/// Serves one connection: request lines in, answers out, until the client goes away,
/// says nothing for too long, or sends what cannot be read.
pub async fn connection<R, W>(reader: R, mut writer: W, hub: HubHandle)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    #[cfg(test)]
    if crate::crash::is_survivable_task_for_test() {
        hub.saw_survivable
            .store(true, std::sync::atomic::Ordering::Release);
    }
    let limits = hub.limits;
    let mut closed = hub.closed.clone();
    let mut lines = LineReader::new(reader, proto::MAX_REQUEST_LINE);
    loop {
        let read = tokio::select! {
            read = lines.next(Some(limits.idle), Some(limits.line)) => read,
            // Nothing is being asked: nothing to say, and no reason to stay.
            () = closing(&mut closed) => return,
        };
        let line = match read {
            Ok(Read::Line(line)) => line,
            Ok(Read::Invalid) => {
                let refusal = Refusal::bad("the line is not UTF-8");
                if say(&mut writer, &refusal.line(), &limits).await {
                    continue;
                }
                return;
            }
            Ok(Read::TooLong) => {
                // Where the next line starts is unknown: said, and closed.
                let refusal = Refusal::new(
                    Code::TooLong,
                    format!(
                        "a request line may be {} bytes at most",
                        proto::MAX_REQUEST_LINE
                    ),
                );
                say(&mut writer, &refusal.line(), &limits).await;
                return;
            }
            Ok(Read::Stalled) => {
                let refusal = Refusal::new(Code::Timeout, "the line was not finished in time");
                say(&mut writer, &refusal.line(), &limits).await;
                return;
            }
            Ok(Read::Eof | Read::Idle) | Err(_) => return,
        };
        if line.trim().is_empty() {
            continue;
        }
        let going = match Request::parse(&line) {
            Err(refusal) => say(&mut writer, &refusal.line(), &limits).await,
            Ok(Request::Rooms) => match hub.rooms().await {
                Ok(rooms) => {
                    let mut going =
                        say(&mut writer, &proto::count_line(rooms.len()), &limits).await;
                    for room in &rooms {
                        going = going && say(&mut writer, &proto::room_line(room), &limits).await;
                    }
                    going
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Send { room, text, key }) => match hub.send(room, text, key).await {
                Ok(event_id) => say(&mut writer, &proto::sent_line(&event_id), &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Read { room, limit }) => match hub.read(room, limit).await {
                Ok((room_id, page)) => tell(&mut writer, &room_id, &page, &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Listen { room }) => match hub.listen(room).await {
                Ok(listening) => {
                    stream(&mut lines, &mut writer, listening, &limits).await;
                    // A stream is the last thing a connection does.
                    false
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Reply {
                room,
                event_id,
                text,
                key,
            }) => match hub.answer(room, event_id, text, key).await {
                Ok(event_id) => say(&mut writer, &proto::sent_line(&event_id), &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Page {
                room,
                before,
                limit,
            }) => match hub.page(room, before, limit).await {
                Ok((room_id, page)) => tell(&mut writer, &room_id, &page, &limits).await,
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Edit {
                room,
                event_id,
                signature,
                text,
                key,
            }) => match hub.edit(room, event_id.clone(), signature, text, key).await {
                Ok(room_id) => {
                    let line = proto::edited_line(&room_id, &event_id);
                    say(&mut writer, &line, &limits).await
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::React {
                room,
                event_id,
                key,
            }) => match hub.react(room, event_id.clone(), key).await {
                Ok((room_id, already)) => {
                    let line = proto::reacted_line(&room_id, &event_id, already);
                    say(&mut writer, &line, &limits).await
                }
                Err(refusal) => refuse(&mut writer, &refusal, &limits).await,
            },
            Ok(Request::Download { room, event_id }) => {
                download(&mut lines, &mut writer, &hub, room, event_id).await
            }
            Ok(Request::Upload(about)) => upload(&mut lines, &mut writer, &hub, about).await,
        };
        if !going {
            return;
        }
    }
}

/// Writes one line; `false` if the client is gone or does not read.
pub(super) async fn say<W: AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
    limits: &Limits,
) -> bool {
    proto::write_line(writer, line, limits.write).await.is_ok()
}

/// Writes down what the hub refused; `false` if the client is gone, or if the refusal
/// is that `serve` is stopping: then this was the connection's last word.
pub(super) async fn refuse<W: AsyncWrite + Unpin>(
    writer: &mut W,
    refusal: &Refusal,
    limits: &Limits,
) -> bool {
    say(writer, &refusal.line(), limits).await && refusal.code != Code::Stopping
}

/// Writes the messages a `read` or a `page` found; `false` if the client is gone.
async fn tell<W: AsyncWrite + Unpin>(
    writer: &mut W,
    room_id: &str,
    page: &Page,
    limits: &Limits,
) -> bool {
    let mut going = say(writer, &proto::read_line(room_id, page), limits).await;
    for message in &page.messages {
        going = going && say(writer, &proto::message_line(message), limits).await;
    }
    going
}

/// Passes a room's news to a listener until it goes away (or says anything: while
/// listening there is nothing to ask), does not read, or the stream has to end.
pub(super) async fn stream<R, W>(
    lines: &mut LineReader<R>,
    writer: &mut W,
    mut listening: Listening,
    limits: &Limits,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if !say(writer, &proto::listening_line(&listening.room_id), limits).await {
        return;
    }
    loop {
        tokio::select! {
            news = listening.news.recv() => match news {
                Some(News::Message(message)) => {
                    if !say(writer, &proto::message_line(&message), limits).await {
                        return;
                    }
                }
                Some(News::Changed(message)) => {
                    if !say(writer, &proto::changed_line(&message), limits).await {
                        return;
                    }
                }
                Some(News::Gap) => {
                    if !say(writer, &proto::gap_line(), limits).await {
                        return;
                    }
                }
                Some(News::End(refusal)) => {
                    say(writer, &refusal.line(), limits).await;
                    return;
                }
                None => {
                    let refusal = Refusal::new(
                        Code::TooSlow,
                        "dropped: messages came faster than they were read",
                    );
                    say(writer, &refusal.line(), limits).await;
                    return;
                }
            },
            _ = lines.next(None, None) => return,
        }
    }
}

#[cfg(test)]
mod tests;
