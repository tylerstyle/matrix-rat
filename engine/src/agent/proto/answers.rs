//! The lines of an answer: how `serve` writes each, and how a client reads them.

use serde_json::{Value, json};

use super::MAX_REASON;
use super::clean::clean_line;
use super::message::{Msg, Page, RoomInfo};
use super::refusal::{Code, Refusal};

pub fn count_line(count: usize) -> String {
    json!({ "ok": true, "count": count }).to_string()
}

pub fn room_line(room: &RoomInfo) -> String {
    json!({ "room": room }).to_string()
}

pub fn sent_line(event_id: &str) -> String {
    json!({ "ok": true, "event_id": event_id }).to_string()
}

/// What stands before the messages of `page`: how many there are, and how far back they go
/// where that is known (see [`Page`]).
pub fn read_line(room_id: &str, page: &Page) -> String {
    let mut line = json!({ "ok": true, "room": room_id, "count": page.messages.len() });
    if page.start {
        line["start"] = true.into();
    }
    if let Some(next) = &page.next {
        line["next"] = next.as_str().into();
    }
    line.to_string()
}

pub fn listening_line(room_id: &str) -> String {
    json!({ "ok": true, "room": room_id }).to_string()
}

pub fn message_line(message: &Msg) -> String {
    json!({ "message": message }).to_string()
}

/// A message was changed as it was asked for.
pub fn edited_line(room_id: &str, event_id: &str) -> String {
    json!({ "ok": true, "room": room_id, "event_id": event_id }).to_string()
}

/// A message has the reaction; `already`: it had it before.
pub fn reacted_line(room_id: &str, event_id: &str, already: bool) -> String {
    json!({ "ok": true, "room": room_id, "event_id": event_id, "already": already }).to_string()
}

/// The message a `download` is about, before anything of its file is fetched, and what
/// the sender calls the file (see [`clean_file_name`](super::clean_file_name)).
pub fn found_line(room_id: &str, message: &Msg, name: Option<&str>) -> String {
    let mut line = json!({ "ok": true, "room": room_id, "message": message });
    if let Some(name) = name {
        line["name"] = name.into();
    }
    line.to_string()
}

/// The line before the bytes of a file: how many follow, and what they are.
pub fn file_line(bytes: usize, mime: &str) -> String {
    json!({ "ok": true, "bytes": bytes, "mime": mime }).to_string()
}

/// `serve` wants the bytes of a file that is to be sent to this room.
pub fn wants_line(room_id: &str, bytes: usize) -> String {
    json!({ "ok": true, "room": room_id, "wants": bytes }).to_string()
}

/// A message that was there before, told again by a `listen` because it changed. The
/// field is outside the message, so that a client that does not know it reads the
/// line as ever (and takes the message for new, as before there was the field).
pub fn changed_line(message: &Msg) -> String {
    json!({ "message": message, "changed": true }).to_string()
}

/// So much came at once that a `listen` is not told all of it: what follows is the
/// newest, and before it something may be missing. A line of its own: a client that
/// does not know it passes over it.
pub fn gap_line() -> String {
    json!({ "gap": true }).to_string()
}

/// A header line: its fields if it says `"ok":true`, the refusal if it says
/// `"ok":false`, and `None` if it is neither.
pub fn parse_header(line: &str) -> Option<Result<serde_json::Map<String, Value>, Refusal>> {
    let Ok(Value::Object(object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    match object.get("ok")?.as_bool()? {
        true => Some(Ok(object)),
        false => {
            let code = object
                .get("error")
                .and_then(Value::as_str)
                .and_then(Code::parse)
                .unwrap_or(Code::Failed);
            let message = object
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some(Err(Refusal::new(code, clean_line(message, MAX_REASON))))
        }
    }
}

/// What a line after the header holds.
pub enum Item {
    Message(Box<Msg>),
    /// A message that was there before, told again by a `listen` because it changed.
    Changed(Box<Msg>),
    /// Something may be missing before the next message of a `listen`.
    Gap,
    Room(RoomInfo),
    /// The stream has to end.
    End(Refusal),
}

/// A line after the header; `None` if it is none of those.
pub fn parse_item(line: &str) -> Option<Item> {
    let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(line) else {
        return None;
    };
    // A refusal first: it has a "message" too, which is its sentence.
    if object.contains_key("ok") {
        return match parse_header(line)? {
            Err(refusal) => Some(Item::End(refusal)),
            Ok(_) => None,
        };
    }
    if let Some(message) = object.remove("message") {
        let changed = object.get("changed").and_then(Value::as_bool) == Some(true);
        return serde_json::from_value(message).ok().map(|message| {
            if changed {
                Item::Changed(Box::new(message))
            } else {
                Item::Message(Box::new(message))
            }
        });
    }
    if object.get("gap").and_then(Value::as_bool) == Some(true) {
        return Some(Item::Gap);
    }
    let room = object.remove("room")?;
    serde_json::from_value(room).ok().map(Item::Room)
}

#[cfg(test)]
mod tests;
