//! What may stand in the parts of a request: a room, a text, an event, an agent's name and
//! signature, a reaction. What may not is refused, with the reason.

use super::clean::{clean_id, clean_outgoing};
use super::refusal::Refusal;
use super::{MAX_AGENT_NAME, MAX_ROOM, MAX_TEXT};

/// The longest word a reaction may be, in characters.
const MAX_KEY_WORD: usize = 20;

/// A room is named by something short that is not blank.
pub fn check_room(room: &str) -> Result<(), Refusal> {
    if room.trim().is_empty() {
        return Err(Refusal::bad("\"room\" is empty"));
    }
    if room.len() > MAX_ROOM {
        return Err(Refusal::bad(format!(
            "\"room\" is longer than {MAX_ROOM} bytes"
        )));
    }
    Ok(())
}

/// A text to send says something and is not longer than [`MAX_TEXT`].
pub fn check_text(text: &str) -> Result<(), Refusal> {
    check_words("text", text)
}

/// The same for the part `name` of a request.
fn check_words(name: &str, text: &str) -> Result<(), Refusal> {
    if text.len() > MAX_TEXT {
        return Err(Refusal::bad(format!(
            "\"{name}\" is longer than {MAX_TEXT} bytes"
        )));
    }
    if crate::text::is_blank(&clean_outgoing(text)) {
        return Err(Refusal::bad(format!("\"{name}\" is empty")));
    }
    Ok(())
}

/// The id of an event, in the part `name` of a request: one that could be handed out,
/// and that begins as every event's does.
pub fn check_event(name: &str, id: &str) -> Result<(), Refusal> {
    if id.starts_with('$') && id.len() > 1 && clean_id(id).is_some() {
        return Ok(());
    }
    Err(Refusal::bad(format!("\"{name}\" is not an event id")))
}

/// What an agent's messages begin with. All agents write from one account, so this is
/// what tells whose a message is.
pub fn signature(name: &str) -> String {
    format!("[{name}] ")
}

/// What a name must not hold: what could end the signature or a line, what a reader
/// or a program could take for the end of a quoted name, and what cannot be seen (two
/// names must not look the same and differ).
fn not_for_a_name(c: char) -> bool {
    let mut one = [0; 4];
    matches!(c, '[' | ']' | '\n' | '"' | '`' | '\\' | '\u{e0000}'..='\u{e007f}')
        || crate::text::unsafe_char(c)
        // A plain space between words is the one blank a name may hold.
        || (c != ' ' && crate::text::is_blank(c.encode_utf8(&mut one)))
}

/// Whether an agent may sign with `name`.
pub fn is_agent_name(name: &str) -> bool {
    name.trim() == name
        && !name.is_empty()
        && !crate::text::is_blank(name)
        && name.chars().count() <= MAX_AGENT_NAME
        && !name.chars().any(not_for_a_name)
}

/// An `edit` names a whole signature, so that it cannot ask for less than an agent's
/// own messages, and its text begins with that signature and says something after it.
pub fn check_signed(signature: &str, text: &str) -> Result<(), Refusal> {
    check_signed_words(signature, "text", text)
}

/// The same for the part `name` of a request.
fn check_signed_words(signature: &str, name: &str, text: &str) -> Result<(), Refusal> {
    check_signature(signature)?;
    check_words(name, text)?;
    match clean_outgoing(text).strip_prefix(signature) {
        None => Err(Refusal::bad(format!(
            "\"{name}\" does not begin with the signature"
        ))),
        Some(said) if crate::text::is_blank(said) => {
            Err(Refusal::bad(format!("\"{name}\" is empty")))
        }
        Some(_) => Ok(()),
    }
}

fn check_signature(signature: &str) -> Result<(), Refusal> {
    let whole = signature
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix("] "))
        .is_some_and(is_agent_name);
    if whole {
        Ok(())
    } else {
        Err(Refusal::bad(
            "\"signature\" must be an agent's name in brackets and a space",
        ))
    }
}

/// What is said with a file: nothing (what an agent sends gets its signature and the
/// file's name then), or a text, which begins with the signature if there is one.
pub fn check_caption(signature: Option<&str>, caption: Option<&str>) -> Result<(), Refusal> {
    match (signature, caption) {
        (Some(signature), Some(caption)) => check_signed_words(signature, "caption", caption),
        (Some(signature), None) => check_signature(signature),
        (None, Some(caption)) => check_words("caption", caption),
        (None, None) => Ok(()),
    }
}

/// What may be a reaction: one emoji (or one other character), or one short word.
/// A reaction is text that goes out unencrypted and that people see beside a message,
/// so there is no room in it for more than that: no blanks, no address.
pub fn check_key(key: &str) -> Result<(), Refusal> {
    use unicode_segmentation::UnicodeSegmentation;
    // Those with joiners and marks in them too: the list knows each as a whole.
    if emojis::get(key).is_some() {
        return Ok(());
    }
    let length = key.chars().count();
    let seen = !crate::text::is_blank(key)
        && !key.chars().any(|c| {
            c.is_whitespace()
                || crate::text::unsafe_char(c)
                || matches!(c, '\u{200b}'..='\u{200d}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
        });
    let one = length <= 8 && key.graphemes(true).nth(1).is_none();
    let word = length <= MAX_KEY_WORD
        && key.contains(char::is_alphanumeric)
        && key
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '+' | '-' | '_' | '!' | '?' | '\''));
    if seen && (one || word) {
        return Ok(());
    }
    Err(Refusal::bad(format!(
        "\"key\" must be one emoji or one word of at most {MAX_KEY_WORD} characters"
    )))
}

#[cfg(test)]
mod tests;
