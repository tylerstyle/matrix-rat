//! Text from outside, made fit to be handed on: names, ids, types and reactions cleaned and
//! cut, and the words of a message without the lines it quotes.

use std::borrow::Cow;

use matrix_sdk::ruma::UserId;
use matrix_sdk::ruma::events::room::message::sanitize::remove_plain_reply_fallback;

use super::hidden::without_hidden;
use super::message::Reaction;
use super::{MAX_BODY, MAX_ID, MAX_KEY, MAX_MIME, MAX_NAME, MAX_REACTIONS};

/// The type a sender states for a file, if it looks like one: `None` for anything
/// that is more, or less, than a type.
pub fn clean_mime(mime: &str) -> Option<String> {
    let part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
    };
    let (kind, subtype) = mime.split_once('/')?;
    (mime.len() <= MAX_MIME && part(kind) && part(subtype)).then(|| mime.to_ascii_lowercase())
}

/// What a sender calls a file, as data to be shown: a name on one line without a path,
/// bounded; `None` if it shows nothing. No file is ever named by it.
pub fn clean_file_name(name: &str) -> Option<String> {
    // Its end counts, where the ending is; an event can hold 64 KiB of the rest.
    let from = name
        .char_indices()
        .rev()
        .nth(MAX_NAME)
        .map_or(0, |(at, _)| at);
    let (name, _) = without_hidden(name.get(from..).unwrap_or_default());
    (!crate::text::is_blank(&name)).then(|| crate::files::safe_name(&name))
}

/// What a file that is sent is called: as [`clean_file_name`], with a word for a name
/// that shows nothing.
pub fn file_name(name: &str) -> String {
    clean_file_name(name).unwrap_or_else(|| "attachment".to_owned())
}

/// The reactions to a message as they are handed out, of `all` with how many people
/// gave each: the first [`MAX_REACTIONS`], cleaned and cut. Those that are the same
/// after that are one, and one that shows nothing is left out.
pub fn reactions<'a>(all: impl IntoIterator<Item = (&'a str, u32)>) -> Vec<Reaction> {
    let mut kept: Vec<Reaction> = Vec::new();
    for (key, count) in all {
        // A key can be as long as an event: what could not be shown is not cleaned.
        let end = key
            .char_indices()
            .nth(8 * MAX_KEY)
            .map_or(key.len(), |(at, _)| at);
        let (key, _) = without_hidden(key.get(..end).unwrap_or_default());
        let key = clean_line(&key, MAX_KEY);
        if count == 0 || crate::text::is_blank(&key) {
            continue;
        }
        if let Some(same) = kept.iter_mut().find(|known| known.key == key) {
            same.count = same.count.saturating_add(count);
        } else if kept.len() < MAX_REACTIONS {
            kept.push(Reaction { key, count });
        }
    }
    kept
}

/// A text on its way out to Matrix: without control characters and the invisible
/// direction overrides. Newlines and tabs stay (code keeps its shape).
pub fn clean_outgoing(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !crate::text::unsafe_char(*c))
        .collect()
}

/// An id (of a room, an event or a user) as it may be handed out: exactly as it is.
/// `None` for one that is empty, longer than [`MAX_ID`], or that holds what a
/// terminal must not get: an id is compared and parsed by whoever receives it, so one
/// that would have to be changed is not handed out at all.
pub fn clean_id(id: &str) -> Option<String> {
    let fine = !id.is_empty()
        && id.len() <= MAX_ID
        && !id.contains(|c: char| c.is_whitespace() || crate::text::unsafe_char(c));
    fine.then(|| id.to_owned())
}

/// One line of text from outside, safe for a terminal and at most `max` characters;
/// what is cut ends with `…`. For names and reasons, which are shown, never for ids.
pub fn clean_line(text: &str, max: usize) -> String {
    let clean = crate::text::sanitize_line(text);
    match clean.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &clean[..at]),
        None => clean,
    }
}

/// What a message says and what its sender is called, as they are handed out.
pub struct Words {
    pub body: String,
    pub sender_name: String,
    /// See [`Msg::truncated`](super::Msg::truncated).
    pub truncated: bool,
    /// See [`Msg::hidden_characters`](super::Msg::hidden_characters).
    pub hidden: bool,
}

impl Words {
    /// Of a message of the kind `kind` (see [`Msg::kind`](super::Msg::kind)), whose `body` and sender's name
    /// are safe for a terminal already.
    pub fn of(kind: &str, body: &str, sender_name: &str) -> Self {
        let (body, hidden) = without_hidden(body);
        let body = match kind {
            "text" | "notice" | "emote" => Cow::Borrowed(without_quoted(&body)),
            _ => body,
        };
        let (sender_name, in_name) = without_hidden(sender_name);
        let (body, truncated) = bounded_body(body.into_owned());
        Self {
            body,
            sender_name: clean_line(&sender_name, MAX_NAME),
            truncated,
            hidden: hidden || in_name,
        }
    }
}

/// `body` without the lines at its start that some clients put before an answer: who is
/// answered, in angle brackets, and what they said.
///
/// Whether the message says that it is an answer does not count. That stands outside the
/// encryption, and the SDK goes by it (it takes the lines out if it does): the words of a
/// message are the same here either way. So the lines go as often as they come, too.
fn without_quoted(body: &str) -> &str {
    let mut left = body;
    while quotes_someone(left) {
        let answer = remove_plain_reply_fallback(left);
        if answer.len() == left.len() {
            break;
        }
        left = answer;
    }
    left
}

/// Whether `body` begins as those lines do: `> <@name:server>`, or `> * <@name:server>`
/// before what somebody did. Any other quote is the sender's own.
fn quotes_someone(body: &str) -> bool {
    body.strip_prefix("> ")
        .map(|line| line.strip_prefix("* ").unwrap_or(line))
        .and_then(|line| line.strip_prefix('<')?.split_once('>'))
        .is_some_and(|(who, _)| !who.contains(char::is_whitespace) && UserId::parse(who).is_ok())
}

/// `body` cut to [`MAX_BODY`] bytes at a character, and whether anything was cut.
pub fn bounded_body(mut body: String) -> (String, bool) {
    if body.len() <= MAX_BODY {
        return (body, false);
    }
    let mut end = MAX_BODY;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    body.truncate(end);
    (body, true)
}

#[cfg(test)]
mod tests;
